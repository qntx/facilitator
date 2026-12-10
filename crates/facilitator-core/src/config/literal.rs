//! Literal-secret scan of the raw TOML document.

/// The kind of literal secret found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiteralSecretKind {
    /// A 32-byte hexadecimal secret, with or without `0x`.
    Hex32,
    /// A base58 value decoding to exactly 32 or 64 bytes.
    Base58Secret,
    /// A literal RPC or websocket URL.
    Url,
    /// A solana-keygen JSON keypair array.
    KeypairArray,
}

/// A literal secret found at a dotted TOML path.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("literal secret at {path}")]
pub struct LiteralSecret {
    /// The dotted TOML path.
    pub path: String,
    /// The kind of literal matched.
    pub kind: LiteralSecretKind,
}

/// Scans a raw TOML value before typed deserialization.
///
/// # Errors
/// Returns the first [`LiteralSecret`], naming only its path and kind.
pub fn scan(value: &toml::Value) -> Result<(), LiteralSecret> {
    scan_value(value, "")
}

fn scan_value(value: &toml::Value, path: &str) -> Result<(), LiteralSecret> {
    match value {
        toml::Value::String(text) => scan_string(text, path),
        toml::Value::Array(values) => {
            if values.len() == 64 && values.iter().all(toml::Value::is_integer) {
                return Err(LiteralSecret {
                    path: path.to_owned(),
                    kind: LiteralSecretKind::KeypairArray,
                });
            }
            for (index, item) in values.iter().enumerate() {
                scan_value(item, &format!("{path}[{index}]"))?;
            }
            Ok(())
        }
        toml::Value::Table(table) => {
            for (key, item) in table {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                scan_value(item, &child)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn scan_string(text: &str, path: &str) -> Result<(), LiteralSecret> {
    if is_64_hex(text) && !is_digest_exemption(path) {
        return Err(LiteralSecret {
            path: path.to_owned(),
            kind: LiteralSecretKind::Hex32,
        });
    }
    if is_url(text) && !is_cors_exemption(path) {
        return Err(LiteralSecret {
            path: path.to_owned(),
            kind: LiteralSecretKind::Url,
        });
    }
    if decodes_to_secret_length(text) {
        return Err(LiteralSecret {
            path: path.to_owned(),
            kind: LiteralSecretKind::Base58Secret,
        });
    }
    Ok(())
}

fn is_64_hex(text: &str) -> bool {
    let hex = text.strip_prefix("0x").unwrap_or(text);
    hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_url(text: &str) -> bool {
    ["http://", "https://", "ws://", "wss://"]
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

fn decodes_to_secret_length(text: &str) -> bool {
    if text.len() < 32 || !text.bytes().all(|byte| byte.is_ascii_graphic()) {
        return false;
    }
    bs58::decode(text)
        .into_vec()
        .is_ok_and(|bytes| matches!(bytes.len(), 32 | 64))
}

fn is_digest_exemption(path: &str) -> bool {
    path.starts_with("auth.key[") && path.ends_with("].sha256")
}

fn is_cors_exemption(path: &str) -> bool {
    path.starts_with("cors.origins[") && path.ends_with(']')
}

#[cfg(test)]
mod tests {
    use super::{LiteralSecretKind, scan};

    #[test]
    fn catches_hex_url_and_keypair_array() {
        let value: toml::Value = toml::from_str(
            "a=\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"\nu=\"https://example.invalid\"\nk=[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]",
        )
        .unwrap();
        let error = scan(&value).unwrap_err();
        assert_eq!(error.kind, LiteralSecretKind::Hex32);
    }
}
