//! Pure metadata frame. No private body, credentials, clocks, environment,
//! network, admission permission or receipt mutation belongs here.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

pub const NATIVE_BINDING_DOMAIN: &str = "qucelerate-gateway/native-request-binding";
const MAX_SAFE: u64 = 9_007_199_254_740_991;
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeBindingInput {
    pub version: u8,
    pub method: String,
    pub operation: String,
    pub deployment_issuer: String,
    pub organization_id: String,
    pub service_account_id: String,
    pub api_key_id: String,
    pub end_user: String,
    pub original_idempotency_key: String,
    pub expected_end_user_version: String,
    pub deadline_ms: String,
    pub body_sha256: String,
}
#[derive(Debug, Error, PartialEq, Eq)]
#[error("invalid_native_binding")]
pub struct NativeBindingError;

pub struct NativeBindingFrame {
    bytes: Vec<u8>,
    sha256: [u8; 32],
}
impl NativeBindingFrame {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn sha256(&self) -> [u8; 32] {
        self.sha256
    }
    pub fn sha256_hex(&self) -> String {
        hex(&self.sha256)
    }
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn canonical_uuid(value: &str) -> bool {
    value.len() == 36 && Uuid::parse_str(value).is_ok_and(|id| id.to_string() == value)
}
fn decimal(value: &str) -> bool {
    (1..=16).contains(&value.len())
        && value.as_bytes()[0] != b'0'
        && value.bytes().all(|b| b.is_ascii_digit())
        && value.parse::<u64>().is_ok_and(|n| n > 0 && n <= MAX_SAFE)
}
fn issuer(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
fn opaque_subject(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
/** All fields, including domain/version, have a u32BE byte length. The last
 * field is raw BODY_SHA256 bytes, never its hex text. Gateway recomputation must
 * eventually use actual authenticated actor fields and the configured issuer;
 * caller-created values alone are not identity or execution evidence. */
pub fn encode_native_binding_frame(
    v: &NativeBindingInput,
) -> Result<NativeBindingFrame, NativeBindingError> {
    if v.version != 1
        || v.method != "POST"
        || v.operation != "chat.stream"
        || !issuer(&v.deployment_issuer)
        || ![&v.organization_id, &v.service_account_id, &v.api_key_id]
            .iter()
            .all(|v| canonical_uuid(v))
        || !opaque_subject(&v.end_user)
        || !(1..=128).contains(&v.original_idempotency_key.len())
        || !v
            .original_idempotency_key
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b))
        || !decimal(&v.expected_end_user_version)
        || !decimal(&v.deadline_ms)
        || v.body_sha256.len() != 64
        || !v
            .body_sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(NativeBindingError);
    }
    let digest: Vec<u8> = v
        .body_sha256
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let digit = |b: u8| if b <= b'9' { b - b'0' } else { b - b'a' + 10 };
            digit(pair[0]) * 16 + digit(pair[1])
        })
        .collect();
    let text = [
        NATIVE_BINDING_DOMAIN,
        "1",
        &v.method,
        &v.operation,
        &v.deployment_issuer,
        &v.organization_id,
        &v.service_account_id,
        &v.api_key_id,
        &v.end_user,
        &v.original_idempotency_key,
        &v.expected_end_user_version,
        &v.deadline_ms,
    ];
    let mut bytes = Vec::new();
    for part in text
        .iter()
        .map(|s| s.as_bytes())
        .chain(std::iter::once(digest.as_slice()))
    {
        let length = u32::try_from(part.len()).map_err(|_| NativeBindingError)?;
        bytes.extend_from_slice(&length.to_be_bytes());
        bytes.extend_from_slice(part);
    }
    let sha256 = Sha256::digest(&bytes).into();
    Ok(NativeBindingFrame { bytes, sha256 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    const FIXTURE: &str = include_str!("fixtures/native-binding-v1.json");
    const PIN: &str = "c879b0b8e689644cd3704427a4a585b5fc9c2181d6db7601a59715bf3bc16b37";
    fn fixture() -> Value {
        serde_json::from_str(FIXTURE).unwrap()
    }
    fn encode(value: Value) -> Result<NativeBindingFrame, NativeBindingError> {
        let input = serde_json::from_value(value).map_err(|_| NativeBindingError)?;
        encode_native_binding_frame(&input)
    }
    #[test]
    fn pins_the_exact_same_synthetic_fixture_as_typescript() {
        assert_eq!(hex(&Sha256::digest(FIXTURE.as_bytes())), PIN);
        assert_eq!(
            include_str!("fixtures/native-binding-v1.sha256").trim(),
            PIN
        );
    }
    #[test]
    fn exact_body_bytes_and_metadata_frames_match_independent_golden_vectors() {
        for v in fixture()["vectors"].as_array().unwrap() {
            let body = v["body"].as_str().unwrap();
            assert_eq!(body.len(), v["bodyBytes"].as_u64().unwrap() as usize);
            assert_eq!(hex(&Sha256::digest(body.as_bytes())), v["bodySha256"]);
            let frame = encode(v["frameInput"].clone()).unwrap();
            assert_eq!(hex(frame.as_bytes()), v["frameHex"]);
            assert_eq!(frame.sha256_hex(), v["frameSha256"]);
            assert_eq!(
                frame.as_bytes().len(),
                v["frameBytes"].as_u64().unwrap() as usize
            );
            let expected: [u8; 32] = Sha256::digest(frame.as_bytes()).into();
            assert_eq!(frame.sha256(), expected);
            let tail = &frame.as_bytes()[frame.as_bytes().len() - 36..];
            assert_eq!(&tail[..4], 32u32.to_be_bytes());
            assert_eq!(hex(&tail[4..]), v["bodySha256"]);
        }
    }
    #[test]
    fn prepared_wrapper_is_rejected_by_existing_legacy_native_dto() {
        for v in fixture()["vectors"].as_array().unwrap() {
            assert!(
                serde_json::from_str::<crate::domain::public_request::ChatBody>(
                    v["body"].as_str().unwrap()
                )
                .is_err()
            );
        }
    }

    #[test]
    fn semantically_equal_json_is_not_normalized_before_hashing() {
        let f = fixture();
        let v = f["vectors"].as_array().unwrap();
        for (a, b) in [(0, 2), (1, 3)] {
            assert_eq!(
                serde_json::from_str::<Value>(v[a]["body"].as_str().unwrap()).unwrap(),
                serde_json::from_str::<Value>(v[b]["body"].as_str().unwrap()).unwrap()
            );
            assert_ne!(v[a]["bodySha256"], v[b]["bodySha256"]);
        }
    }
    #[test]
    fn each_bound_actor_or_request_field_changes_the_golden_digest() {
        let f = fixture();
        let base = &f["vectors"][0];
        for change in f["tamperVariants"].as_array().unwrap() {
            let mut value = base["frameInput"].clone();
            value[change["field"].as_str().unwrap()] = change["value"].clone();
            let frame = encode(value).unwrap();
            assert_eq!(hex(frame.as_bytes()), change["frameHex"]);
            assert_eq!(frame.sha256_hex(), change["frameSha256"]);
            assert_ne!(change["frameSha256"], base["frameSha256"]);
        }
    }
    #[test]
    fn rejects_noncanonical_invalid_overflow_and_extra_credential_fields() {
        let f = fixture();
        for change in f["invalidFrames"].as_array().unwrap() {
            let mut value = f["vectors"][0]["frameInput"].clone();
            value[change["field"].as_str().unwrap()] = change["value"].clone();
            assert!(matches!(encode(value), Err(NativeBindingError)));
        }
        for field in ["body", "bearer", "privateClaimToken"] {
            let mut value = f["vectors"][0]["frameInput"].clone();
            value[field] = "synthetic".into();
            assert!(matches!(encode(value), Err(NativeBindingError)));
        }
    }
    #[test]
    fn body_boundary_vectors_hash_raw_bytes_without_claiming_frame_validation_bounds_body_size() {
        // The frame contains only the digest. SDK preparation/future ingress,
        // not a metadata-only hash codec, must enforce the private body cap.
        for v in fixture()["bodyLimits"].as_array().unwrap() {
            let body = format!(
                "{}{}{}",
                v["bodyPrefix"].as_str().unwrap(),
                "x".repeat(v["repeatCount"].as_u64().unwrap() as usize),
                v["bodySuffix"].as_str().unwrap()
            );
            assert_eq!(body.len(), v["bodyBytes"].as_u64().unwrap() as usize);
            assert_eq!(hex(&Sha256::digest(body.as_bytes())), v["bodySha256"]);
            assert_eq!(body.len() <= 65_536, v["valid"].as_bool().unwrap());
        }
    }
    #[test]
    fn encoding_does_not_mutate_input_or_renew_expired_deadlines() {
        let f = fixture();
        let mut input: NativeBindingInput =
            serde_json::from_value(f["vectors"][0]["frameInput"].clone()).unwrap();
        input.deadline_ms = "1".into();
        let before = serde_json::to_value(&input).unwrap();
        let first = encode_native_binding_frame(&input).unwrap();
        assert_eq!(serde_json::to_value(&input).unwrap(), before);
        input.original_idempotency_key = "changed".into();
        assert_ne!(
            first.sha256(),
            encode_native_binding_frame(&input).unwrap().sha256()
        );
    }
}
