use std::time::{SystemTime, UNIX_EPOCH};

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::error::{ErrorKind, SadehError};

type HmacSha256 = Hmac<Sha256>;

/// Generate `num_bytes` of OS CSPRNG randomness encoded as lowercase hex.
pub fn random_token_hex(num_bytes: usize) -> Result<String, SadehError> {
    if num_bytes == 0 || num_bytes > 1024 {
        return Err(SadehError::bad_request(
            "num_bytes must be between 1 and 1024",
        ));
    }
    let mut buf = vec![0u8; num_bytes];
    getrandom::fill(&mut buf)
        .map_err(|e| SadehError::internal(format!("OS randomness failure: {e}")))?;
    let mut out = String::with_capacity(num_bytes * 2);
    for b in buf {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

/// Hash a password using Argon2id with a CSPRNG-generated salt (PHC string format).
pub fn hash_password(password: &str) -> Result<String, SadehError> {
    if password.is_empty() {
        return Err(SadehError::bad_request("password must not be empty"));
    }
    let mut salt_bytes = [0u8; 16];
    getrandom::fill(&mut salt_bytes)
        .map_err(|e| SadehError::internal(format!("OS randomness failure: {e}")))?;
    let salt = SaltString::encode_b64(&salt_bytes)
        .map_err(|e| SadehError::internal(format!("salt encoding failed: {e}")))?;
    let argon2 = Argon2::default(); // Argon2id v0x13 with OWASP-aligned defaults (m=19MiB, t=2, p=1)
    let hash = argon2
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| SadehError::internal(format!("password hashing failed: {e}")))?;
    Ok(hash.to_string())
}

/// Verify a plaintext password against an Argon2id PHC hash string.
pub fn verify_password(password: &str, phc_hash: &str) -> Result<bool, SadehError> {
    let parsed = PasswordHash::new(phc_hash)
        .map_err(|_| SadehError::bad_request("invalid password hash format"))?;
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

/// Compute HMAC-SHA256 tag over `data` using `secret`.
pub fn hmac_sha256(secret: &[u8], data: &[u8]) -> Result<[u8; 32], SadehError> {
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|e| SadehError::internal(format!("invalid HMAC key: {e}")))?;
    mac.update(data);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    Ok(out)
}

/// Sign a cookie/session value as `s:<value>.<base64url(hmac)>`.
pub fn sign_value(value: &str, secret: &[u8]) -> Result<String, SadehError> {
    let tag = hmac_sha256(secret, value.as_bytes())?;
    let sig = URL_SAFE_NO_PAD.encode(tag);
    Ok(format!("s:{value}.{sig}"))
}

/// Verify and unwrap a signed value using constant-time MAC comparison.
pub fn unsign_value(signed: &str, secret: &[u8]) -> Option<String> {
    let body = signed.strip_prefix("s:")?;
    let (value, sig_b64) = body.rsplit_once('.')?;
    let expected = hmac_sha256(secret, value.as_bytes()).ok()?;
    let provided = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
    if provided.len() == expected.len() && bool::from(provided.ct_eq(&expected)) {
        Some(value.to_owned())
    } else {
        None
    }
}

/// Create an HS256 JWT from a JSON payload object.
pub fn jwt_create_hs256(payload: &Value, secret: &[u8]) -> Result<String, SadehError> {
    if secret.is_empty() {
        return Err(SadehError::config("JWT secret must not be empty"));
    }
    if !payload.is_object() {
        return Err(SadehError::bad_request("JWT payload must be a JSON object"));
    }
    let header_json = serde_json::to_vec(&json!({"alg": "HS256", "typ": "JWT"}))
        .map_err(|e| SadehError::internal(format!("JWT header encoding failed: {e}")))?;
    let payload_json = serde_json::to_vec(payload)
        .map_err(|e| SadehError::internal(format!("JWT payload encoding failed: {e}")))?;

    let header_b64 = URL_SAFE_NO_PAD.encode(header_json);
    let payload_b64 = URL_SAFE_NO_PAD.encode(payload_json);
    let signing_input = format!("{header_b64}.{payload_b64}");
    let sig = hmac_sha256(secret, signing_input.as_bytes())?;
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig);
    Ok(format!("{signing_input}.{sig_b64}"))
}

/// Verify an HS256 JWT strictly (rejects `alg != "HS256"`, invalid signatures,
/// expired `exp`, premature `nbf`, and mismatched `iss`/`aud`).
pub fn jwt_verify_hs256(
    token: &str,
    secret: &[u8],
    issuer: Option<&str>,
    audience: Option<&str>,
    leeway_secs: u64,
) -> Result<Value, SadehError> {
    if secret.is_empty() {
        return Err(SadehError::config("JWT secret must not be empty"));
    }
    let mut parts = token.split('.');
    let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(SadehError::new(
            ErrorKind::BadRequest,
            "Invalid JWT format",
        ));
    };

    // Parse header and strictly pin algorithm to HS256 before trusting anything.
    let header_bytes = URL_SAFE_NO_PAD
        .decode(header_b64)
        .map_err(|_| SadehError::new(ErrorKind::BadRequest, "Invalid JWT header encoding"))?;
    let header: Value = serde_json::from_slice(&header_bytes)
        .map_err(|_| SadehError::new(ErrorKind::BadRequest, "Invalid JWT header JSON"))?;
    if header.get("alg").and_then(Value::as_str) != Some("HS256") {
        return Err(SadehError::new(
            ErrorKind::BadRequest,
            "Unsupported JWT algorithm (only HS256 is permitted)",
        ));
    }

    // Constant-time HMAC-SHA256 signature verification.
    let signing_input = format!("{header_b64}.{payload_b64}");
    let expected = hmac_sha256(secret, signing_input.as_bytes())?;
    let provided = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| SadehError::new(ErrorKind::BadRequest, "Invalid JWT signature encoding"))?;
    if provided.len() != expected.len() || !bool::from(provided.ct_eq(&expected)) {
        return Err(SadehError::new(
            ErrorKind::BadRequest,
            "Invalid JWT signature",
        ));
    }

    validate_jwt_claims(payload_b64, issuer, audience, leeway_secs)
}

/// Generate a fresh Ed25519 keypair encoded as `(private_seed_b64url, public_key_b64url)`.
pub fn ed25519_generate_keypair_b64() -> Result<(String, String), SadehError> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed)
        .map_err(|e| SadehError::internal(format!("OS randomness failure: {e}")))?;
    let signing_key = SigningKey::from_bytes(&seed);
    let verifying_key = signing_key.verifying_key();
    Ok((
        URL_SAFE_NO_PAD.encode(signing_key.to_bytes()),
        URL_SAFE_NO_PAD.encode(verifying_key.to_bytes()),
    ))
}

/// Create an EdDSA (`Ed25519`) JWT from a JSON payload and base64url-encoded 32-byte seed.
pub fn jwt_create_eddsa(payload: &Value, private_key_b64: &str) -> Result<String, SadehError> {
    if !payload.is_object() {
        return Err(SadehError::bad_request("JWT payload must be a JSON object"));
    }
    let seed_bytes = URL_SAFE_NO_PAD
        .decode(private_key_b64.trim())
        .map_err(|_| SadehError::config("Invalid Ed25519 private key encoding"))?;
    let seed: [u8; 32] = seed_bytes
        .try_into()
        .map_err(|_| SadehError::config("Ed25519 private key seed must be 32 bytes"))?;
    let signing_key = SigningKey::from_bytes(&seed);

    let header_json = serde_json::to_vec(&json!({"alg": "EdDSA", "typ": "JWT"}))
        .map_err(|e| SadehError::internal(format!("JWT header encoding failed: {e}")))?;
    let payload_json = serde_json::to_vec(payload)
        .map_err(|e| SadehError::internal(format!("JWT payload encoding failed: {e}")))?;

    let header_b64 = URL_SAFE_NO_PAD.encode(header_json);
    let payload_b64 = URL_SAFE_NO_PAD.encode(payload_json);
    let signing_input = format!("{header_b64}.{payload_b64}");
    let sig = signing_key.sign(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
    Ok(format!("{signing_input}.{sig_b64}"))
}

/// Verify an EdDSA (`Ed25519`) JWT strictly (rejects `alg != "EdDSA"`, invalid signatures,
/// expired `exp`, premature `nbf`, and mismatched `iss`/`aud`).
pub fn jwt_verify_eddsa(
    token: &str,
    public_key_b64: &str,
    issuer: Option<&str>,
    audience: Option<&str>,
    leeway_secs: u64,
) -> Result<Value, SadehError> {
    let pub_bytes = URL_SAFE_NO_PAD
        .decode(public_key_b64.trim())
        .map_err(|_| SadehError::config("Invalid Ed25519 public key encoding"))?;
    let pub_arr: [u8; 32] = pub_bytes
        .try_into()
        .map_err(|_| SadehError::config("Ed25519 public key must be 32 bytes"))?;
    let verifying_key = VerifyingKey::from_bytes(&pub_arr)
        .map_err(|_| SadehError::config("Invalid Ed25519 public key"))?;

    let mut parts = token.split('.');
    let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(SadehError::new(ErrorKind::BadRequest, "Invalid JWT format"));
    };

    let header_bytes = URL_SAFE_NO_PAD
        .decode(header_b64)
        .map_err(|_| SadehError::new(ErrorKind::BadRequest, "Invalid JWT header encoding"))?;
    let header: Value = serde_json::from_slice(&header_bytes)
        .map_err(|_| SadehError::new(ErrorKind::BadRequest, "Invalid JWT header JSON"))?;
    if header.get("alg").and_then(Value::as_str) != Some("EdDSA") {
        return Err(SadehError::new(
            ErrorKind::BadRequest,
            "Unsupported JWT algorithm (only EdDSA is permitted)",
        ));
    }

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| SadehError::new(ErrorKind::BadRequest, "Invalid JWT signature encoding"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| SadehError::new(ErrorKind::BadRequest, "Invalid JWT signature length"))?;
    let sig = Signature::from_bytes(&sig_arr);

    let signing_input = format!("{header_b64}.{payload_b64}");
    verifying_key
        .verify(signing_input.as_bytes(), &sig)
        .map_err(|_| SadehError::new(ErrorKind::BadRequest, "Invalid JWT signature"))?;

    validate_jwt_claims(payload_b64, issuer, audience, leeway_secs)
}

fn validate_jwt_claims(
    payload_b64: &str,
    issuer: Option<&str>,
    audience: Option<&str>,
    leeway_secs: u64,
) -> Result<Value, SadehError> {
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| SadehError::new(ErrorKind::BadRequest, "Invalid JWT payload encoding"))?;
    let payload: Value = serde_json::from_slice(&payload_bytes)
        .map_err(|_| SadehError::new(ErrorKind::BadRequest, "Invalid JWT payload JSON"))?;
    if !payload.is_object() {
        return Err(SadehError::new(
            ErrorKind::BadRequest,
            "Invalid JWT payload object",
        ));
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    if let Some(exp) = payload.get("exp").and_then(Value::as_u64) {
        if now > exp.saturating_add(leeway_secs) {
            return Err(SadehError::new(ErrorKind::BadRequest, "JWT has expired"));
        }
    }
    if let Some(nbf) = payload.get("nbf").and_then(Value::as_u64) {
        if now.saturating_add(leeway_secs) < nbf {
            return Err(SadehError::new(
                ErrorKind::BadRequest,
                "JWT is not yet valid",
            ));
        }
    }
    if let Some(expected_iss) = issuer {
        if payload.get("iss").and_then(Value::as_str) != Some(expected_iss) {
            return Err(SadehError::new(
                ErrorKind::BadRequest,
                "Invalid JWT issuer",
            ));
        }
    }
    if let Some(expected_aud) = audience {
        let matched = match payload.get("aud") {
            Some(Value::String(s)) => s == expected_aud,
            Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some(expected_aud)),
            _ => false,
        };
        if !matched {
            return Err(SadehError::new(
                ErrorKind::BadRequest,
                "Invalid JWT audience",
            ));
        }
    }

    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argon2id_hashes_and_verifies_password() {
        let hash = hash_password("correct-horse-battery-staple").unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password("correct-horse-battery-staple", &hash).unwrap());
        assert!(!verify_password("wrong-password", &hash).unwrap());
    }

    #[test]
    fn signs_and_verifies_values_constant_time() {
        let secret = b"super-secret-signing-key-32bytes";
        let signed = sign_value("sid_12345", secret).unwrap();
        assert_eq!(unsign_value(&signed, secret).as_deref(), Some("sid_12345"));
        assert_eq!(unsign_value(&signed, b"wrong-key"), None);
        assert_eq!(unsign_value("s:sid_12345.tampered", secret), None);
    }

    #[test]
    fn jwt_roundtrip_expiry_and_alg_pinning() {
        let secret = b"jwt-signing-secret-key-at-least-32b";
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let payload = json!({
            "user_id": 42,
            "iss": "sadeh",
            "aud": ["web", "api"],
            "exp": now + 60,
        });
        let tok = jwt_create_hs256(&payload, secret).unwrap();
        let decoded = jwt_verify_hs256(&tok, secret, Some("sadeh"), Some("api"), 0).unwrap();
        assert_eq!(decoded["user_id"], 42);
        assert!(jwt_verify_hs256(&tok, b"wrong", None, None, 0).is_err());
        assert!(jwt_verify_hs256(&tok, secret, Some("other"), None, 0).is_err());

        // Expired token rejected.
        let expired = jwt_create_hs256(&json!({"exp": now.saturating_sub(10)}), secret).unwrap();
        assert!(jwt_verify_hs256(&expired, secret, None, None, 0).is_err());

        // `alg: none` forgery rejected.
        let none_hdr = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
        let body = URL_SAFE_NO_PAD.encode(br#"{"user_id":1}"#);
        let forged = format!("{none_hdr}.{body}.");
        assert!(jwt_verify_hs256(&forged, secret, None, None, 0).is_err());
    }

    #[test]
    fn jwt_eddsa_roundtrip_and_alg_confusion_rejected() {
        let (priv_b64, pub_b64) = ed25519_generate_keypair_b64().unwrap();
        let (_, other_pub) = ed25519_generate_keypair_b64().unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let payload = json!({
            "sub": "alice",
            "iss": "sadeh",
            "aud": "api",
            "exp": now + 60,
        });
        let tok = jwt_create_eddsa(&payload, &priv_b64).unwrap();
        let decoded = jwt_verify_eddsa(&tok, &pub_b64, Some("sadeh"), Some("api"), 0).unwrap();
        assert_eq!(decoded["sub"], "alice");
        assert!(jwt_verify_eddsa(&tok, &other_pub, None, None, 0).is_err());

        // Cross-algorithm confusion rejected both ways.
        let hs_tok = jwt_create_hs256(&payload, pub_b64.as_bytes()).unwrap();
        assert!(jwt_verify_eddsa(&hs_tok, &pub_b64, None, None, 0).is_err());
        assert!(jwt_verify_hs256(&tok, pub_b64.as_bytes(), None, None, 0).is_err());

        // Expired token rejected.
        let expired = jwt_create_eddsa(&json!({"exp": now.saturating_sub(10)}), &priv_b64).unwrap();
        assert!(jwt_verify_eddsa(&expired, &pub_b64, None, None, 0).is_err());
    }
}
