//! Canonical binary encoding for deterministic cryptographic hashing.
//!
//! Shared by Refresh verification (`commands::refresh::execute::verify`) and
//! Query Lab rewrite equivalence (`commands::query_lab::rewrite`). Both callers
//! require exact, type-tagged, length-prefixed encodings that distinguish NULL
//! from empty strings, sort JSON object keys deterministically, and refuse lossy
//! floating-point JSON numbers, while differing in a few deliberate policy
//! choices (scale-preserving vs normalized decimals, order-preserving big-endian
//! integers vs base-10 text, raw-byte envelopes vs plain hex) captured in
//! [`CanonicalOptions`].

use std::str::FromStr;

use serde_json::Value;
use sha2::{Digest, Sha256};

/// Default error returned by [`canonical_json`] when a JSON number cannot be
/// represented as an exact `i64` or `u64`.
pub const DEFAULT_JSON_NUMBER_ERR: &str =
    "JSON number is not an exact i64/u64; refusing lossy f64 verification";

/// How `Value::Null` is encoded by [`canonical_cell`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NullEncoding {
    /// `b'z'` followed by an 8-byte big-endian zero length (9 bytes).
    LengthPrefixed,
    /// Single `b'z'` byte (1 byte).
    BareTag,
}

/// How exact integers are encoded by [`canonical_cell`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntEncoding {
    /// Order-preserving big-endian 16-byte XOR-sign representation (`i128`),
    /// so byte-lexicographic sorting matches signed numeric ordering.
    OrderedBigEndian,
    /// Canonical base-10 ASCII text of `i128`.
    DecimalText,
}

/// How exact decimals are encoded by [`canonical_cell`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecimalEncoding {
    /// Validate as `rust_decimal::Decimal`, then preserve the raw text so
    /// trailing scale (`"1.00"` vs `"1.0"`) remains distinguishable.
    PreserveScale,
    /// Validate as `rust_decimal::Decimal`, then normalize so `"1.00"` and
    /// `"1.0"` hash identically.
    Normalized,
}

/// How boolean values are encoded by [`canonical_cell`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoolEncoding {
    /// Fold into integer encoding (`"1"` / `"0"` -> [`IntEncoding`]).
    AsInteger,
    /// Tag `b'b'` with a 1-byte payload (`0` or `1`), accepting JSON booleans,
    /// `"1"`/`"0"`, `"true"`/`"false"` (case-insensitive), or `1`/`0`.
    TaggedByte,
}

/// How binary payloads are decoded from JSON values by [`canonical_cell`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryEncoding<'a> {
    /// Require a single-key JSON object `{ key: "<hex>" }`.
    HexEnvelope(&'a str),
    /// Require a plain hexadecimal JSON string (e.g. PostgreSQL `BYTEA`).
    PlainHex {
        not_text_err: &'a str,
        invalid_hex_err: &'a str,
    },
}

/// Coarse canonical cell category, resolved by the caller's catalog or engine
/// type rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanonicalKind {
    Integer,
    Boolean,
    Decimal,
    Binary,
    TextOrTemporal,
    Json,
}

/// Caller policy knobs for [`canonical_cell`], preserving byte-for-byte hash
/// stability and exact error messages for each caller.
#[derive(Debug, Clone, Copy)]
pub struct CanonicalOptions<'a> {
    pub null_encoding: NullEncoding,
    pub int_encoding: IntEncoding,
    pub decimal_encoding: DecimalEncoding,
    pub bool_encoding: BoolEncoding,
    pub binary_encoding: BinaryEncoding<'a>,
    pub scalar_type_err: &'a str,
    pub int_err: &'a str,
    pub decimal_err: &'a str,
    pub bool_err: &'a str,
    pub json_number_err: &'a str,
}

/// Feed a big-endian `u64` length prefix followed by `bytes` into a SHA-256
/// hasher so adjacent fields can never collide.
pub fn update_len_prefixed(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

/// Append a big-endian `u64` length prefix followed by `bytes` to `output`.
pub fn push_len_prefixed(output: &mut Vec<u8>, bytes: &[u8]) {
    output.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    output.extend_from_slice(bytes);
}

/// Frame a single type tag byte + big-endian `u64` payload length + payload.
pub fn encode_tagged(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(1 + 8 + payload.len());
    output.push(tag);
    push_len_prefixed(&mut output, payload);
    output
}

/// Extract canonical text from a scalar JSON value (`String`, `Number`, or
/// `Bool` -> `"1"`/`"0"`).
pub fn scalar_text(value: &Value, err_msg: &str) -> Result<String, String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        Value::Number(number) => Ok(number.to_string()),
        Value::Bool(value) => Ok(if *value { "1" } else { "0" }.into()),
        _ => Err(err_msg.into()),
    }
}

/// Decode a raw-byte JSON envelope `{ envelope_key: "<hex>" }`, refusing bare
/// text strings or multi-key objects so text/hex ambiguity is impossible.
pub fn decode_binary_envelope(value: &Value, envelope_key: &str) -> Result<Vec<u8>, String> {
    let object = value.as_object().ok_or_else(|| {
        String::from(
            "binary value has no raw-byte envelope; verification refuses a text/hex ambiguity",
        )
    })?;
    if object.len() != 1 {
        return Err(String::from(
            "binary value has an invalid raw-byte envelope",
        ));
    }
    let encoded = object
        .get(envelope_key)
        .and_then(Value::as_str)
        .ok_or_else(|| String::from("binary value has an invalid raw-byte envelope"))?;
    hex::decode(encoded)
        .map_err(|_| String::from("binary raw-byte envelope is not valid hexadecimal"))
}

/// Canonical byte encoding for a JSON value using [`DEFAULT_JSON_NUMBER_ERR`].
pub fn canonical_json(value: &Value, output: &mut Vec<u8>) -> Result<(), String> {
    canonical_json_with_error(value, output, DEFAULT_JSON_NUMBER_ERR)
}

/// Canonical byte encoding for a JSON value:
/// - `Null` -> `b'z'`
/// - `Bool(v)` -> `b'b'`, `u8::from(v)`
/// - `Number(n)` -> `b'n'`, len-prefixed exact `i64`/`u64` decimal string
///   (refuses non-exact floats with `non_exact_number_err`)
/// - `String(s)` -> `b's'`, len-prefixed UTF-8 bytes
/// - `Array(a)` -> `b'a'`, `u64` count, then each element encoded and len-prefixed
/// - `Object(o)` -> `b'o'`, `u64` count, entries sorted by UTF-8 key, each key
///   and encoded value len-prefixed
pub fn canonical_json_with_error(
    value: &Value,
    output: &mut Vec<u8>,
    non_exact_number_err: &str,
) -> Result<(), String> {
    match value {
        Value::Null => output.push(b'z'),
        Value::Bool(value) => {
            output.push(b'b');
            output.push(u8::from(*value));
        }
        Value::Number(number) => {
            let exact = number
                .as_i64()
                .map(|value| value.to_string())
                .or_else(|| number.as_u64().map(|value| value.to_string()))
                .ok_or_else(|| non_exact_number_err.to_string())?;
            output.push(b'n');
            push_len_prefixed(output, exact.as_bytes());
        }
        Value::String(text) => {
            output.push(b's');
            push_len_prefixed(output, text.as_bytes());
        }
        Value::Array(values) => {
            output.push(b'a');
            output.extend_from_slice(&(values.len() as u64).to_be_bytes());
            for value in values {
                let mut encoded = Vec::new();
                canonical_json_with_error(value, &mut encoded, non_exact_number_err)?;
                push_len_prefixed(output, &encoded);
            }
        }
        Value::Object(values) => {
            output.push(b'o');
            output.extend_from_slice(&(values.len() as u64).to_be_bytes());
            let mut entries = values.iter().collect::<Vec<_>>();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            for (key, value) in entries {
                push_len_prefixed(output, key.as_bytes());
                let mut encoded = Vec::new();
                canonical_json_with_error(value, &mut encoded, non_exact_number_err)?;
                push_len_prefixed(output, &encoded);
            }
        }
    }
    Ok(())
}

fn encode_integer(value: &Value, opts: &CanonicalOptions<'_>) -> Result<(u8, Vec<u8>), String> {
    let text = scalar_text(value, opts.scalar_type_err)?;
    let parsed = text
        .parse::<i128>()
        .map_err(|_| opts.int_err.to_string())?;
    let payload = match opts.int_encoding {
        IntEncoding::OrderedBigEndian => {
            let ordered = (parsed as u128) ^ (1_u128 << 127);
            ordered.to_be_bytes().to_vec()
        }
        IntEncoding::DecimalText => parsed.to_string().into_bytes(),
    };
    Ok((b'i', payload))
}

/// Canonical byte encoding for one typed cell according to `opts`.
pub fn canonical_cell(
    kind: CanonicalKind,
    value: &Value,
    opts: &CanonicalOptions<'_>,
) -> Result<Vec<u8>, String> {
    if value.is_null() {
        return Ok(match opts.null_encoding {
            NullEncoding::LengthPrefixed => encode_tagged(b'z', &[]),
            NullEncoding::BareTag => vec![b'z'],
        });
    }
    let (tag, payload) = match kind {
        CanonicalKind::Integer => encode_integer(value, opts)?,
        CanonicalKind::Boolean => match opts.bool_encoding {
            BoolEncoding::AsInteger => encode_integer(value, opts)?,
            BoolEncoding::TaggedByte => {
                let flag = match value {
                    Value::Bool(v) => *v,
                    Value::String(text)
                        if text == "1" || text.eq_ignore_ascii_case("true") =>
                    {
                        true
                    }
                    Value::String(text)
                        if text == "0" || text.eq_ignore_ascii_case("false") =>
                    {
                        false
                    }
                    Value::Number(number) if number.as_u64() == Some(1) => true,
                    Value::Number(number) if number.as_u64() == Some(0) => false,
                    _ => return Err(opts.bool_err.into()),
                };
                (b'b', vec![u8::from(flag)])
            }
        },
        CanonicalKind::Decimal => {
            let text = scalar_text(value, opts.scalar_type_err)?;
            let parsed = rust_decimal::Decimal::from_str(&text)
                .map_err(|_| opts.decimal_err.to_string())?;
            let payload = match opts.decimal_encoding {
                DecimalEncoding::PreserveScale => text.into_bytes(),
                DecimalEncoding::Normalized => parsed.normalize().to_string().into_bytes(),
            };
            (b'd', payload)
        }
        CanonicalKind::Binary => {
            let bytes = match opts.binary_encoding {
                BinaryEncoding::HexEnvelope(key) => decode_binary_envelope(value, key)?,
                BinaryEncoding::PlainHex {
                    not_text_err,
                    invalid_hex_err,
                } => {
                    let encoded = value
                        .as_str()
                        .ok_or_else(|| not_text_err.to_string())?;
                    hex::decode(encoded).map_err(|_| invalid_hex_err.to_string())?
                }
            };
            (b'b', bytes)
        }
        CanonicalKind::TextOrTemporal => {
            (b's', scalar_text(value, opts.scalar_type_err)?.into_bytes())
        }
        CanonicalKind::Json => {
            let mut encoded = Vec::new();
            canonical_json_with_error(value, &mut encoded, opts.json_number_err)?;
            (b'j', encoded)
        }
    };
    Ok(encode_tagged(tag, &payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TEST_BIN_KEY: &str = "__txui_test_bin_hex";

    const REFRESH_STYLE: CanonicalOptions<'static> = CanonicalOptions {
        null_encoding: NullEncoding::LengthPrefixed,
        int_encoding: IntEncoding::OrderedBigEndian,
        decimal_encoding: DecimalEncoding::PreserveScale,
        bool_encoding: BoolEncoding::AsInteger,
        binary_encoding: BinaryEncoding::HexEnvelope(TEST_BIN_KEY),
        scalar_type_err: "scalar mismatch",
        int_err: "bad int",
        decimal_err: "bad dec",
        bool_err: "bad bool",
        json_number_err: DEFAULT_JSON_NUMBER_ERR,
    };

    const QUERY_LAB_STYLE: CanonicalOptions<'static> = CanonicalOptions {
        null_encoding: NullEncoding::BareTag,
        int_encoding: IntEncoding::DecimalText,
        decimal_encoding: DecimalEncoding::Normalized,
        bool_encoding: BoolEncoding::TaggedByte,
        binary_encoding: BinaryEncoding::PlainHex {
            not_text_err: "not hex text",
            invalid_hex_err: "bad hex",
        },
        scalar_type_err: "scalar mismatch",
        int_err: "bad int",
        decimal_err: "bad dec",
        bool_err: "bad bool",
        json_number_err: "lossy float refused",
    };

    #[test]
    fn canonical_json_sorts_object_keys_and_prevents_boundary_collisions() {
        let mut left = Vec::new();
        let mut right = Vec::new();
        canonical_json(&json!({"b": 2, "a": [1, true, null, "hi"]}), &mut left).unwrap();
        canonical_json(&json!({"a": [1, true, null, "hi"], "b": 2}), &mut right).unwrap();
        assert_eq!(left, right);

        let mut split_a = Vec::new();
        let mut split_b = Vec::new();
        canonical_json(&json!(["ab", "c"]), &mut split_a).unwrap();
        canonical_json(&json!(["a", "bc"]), &mut split_b).unwrap();
        assert_ne!(split_a, split_b);
    }

    #[test]
    fn canonical_json_accepts_large_u64_and_refuses_floats() {
        let mut out = Vec::new();
        canonical_json(&json!({"big": 9007199254740993_u64, "neg": -42_i64}), &mut out).unwrap();
        assert!(!out.is_empty());

        let err = canonical_json(&json!({"ratio": 1.5}), &mut Vec::new()).unwrap_err();
        assert!(err.contains("lossy f64"));
        assert!(!err.contains("1.5"));

        let custom = canonical_json_with_error(&json!(2.25), &mut Vec::new(), "custom err")
            .unwrap_err();
        assert_eq!(custom, "custom err");
    }

    #[test]
    fn null_encodings_preserve_caller_wire_formats() {
        let len_prefixed =
            canonical_cell(CanonicalKind::TextOrTemporal, &Value::Null, &REFRESH_STYLE).unwrap();
        assert_eq!(len_prefixed, vec![b'z', 0, 0, 0, 0, 0, 0, 0, 0]);

        let bare =
            canonical_cell(CanonicalKind::TextOrTemporal, &Value::Null, &QUERY_LAB_STYLE).unwrap();
        assert_eq!(bare, vec![b'z']);

        let empty_str =
            canonical_cell(CanonicalKind::TextOrTemporal, &json!(""), &QUERY_LAB_STYLE).unwrap();
        assert_ne!(bare, empty_str);
    }

    #[test]
    fn integer_and_decimal_policies_match_refresh_and_query_lab() {
        let neg_eleven =
            canonical_cell(CanonicalKind::Integer, &json!(-11), &REFRESH_STYLE).unwrap();
        let neg_two = canonical_cell(CanonicalKind::Integer, &json!(-2), &REFRESH_STYLE).unwrap();
        let pos_one = canonical_cell(CanonicalKind::Integer, &json!(1), &REFRESH_STYLE).unwrap();
        assert!(neg_eleven < neg_two);
        assert!(neg_two < pos_one);

        let text_int =
            canonical_cell(CanonicalKind::Integer, &json!(-42), &QUERY_LAB_STYLE).unwrap();
        assert_eq!(text_int, encode_tagged(b'i', b"-42"));

        // Refresh preserves scale ("1.00" != "1.0"), Query Lab normalizes ("1.00" == "1.0").
        let r_one = canonical_cell(CanonicalKind::Decimal, &json!("1.0"), &REFRESH_STYLE).unwrap();
        let r_scaled =
            canonical_cell(CanonicalKind::Decimal, &json!("1.00"), &REFRESH_STYLE).unwrap();
        assert_ne!(r_one, r_scaled);

        let q_one =
            canonical_cell(CanonicalKind::Decimal, &json!("1.0"), &QUERY_LAB_STYLE).unwrap();
        let q_scaled =
            canonical_cell(CanonicalKind::Decimal, &json!("1.00"), &QUERY_LAB_STYLE).unwrap();
        assert_eq!(q_one, q_scaled);
    }

    #[test]
    fn boolean_and_binary_policies_enforce_strict_decoding() {
        for truthy in [json!(true), json!("true"), json!("TRUE"), json!("1"), json!(1)] {
            assert_eq!(
                canonical_cell(CanonicalKind::Boolean, &truthy, &QUERY_LAB_STYLE).unwrap(),
                encode_tagged(b'b', &[1])
            );
        }
        for falsy in [json!(false), json!("false"), json!("0"), json!(0)] {
            assert_eq!(
                canonical_cell(CanonicalKind::Boolean, &falsy, &QUERY_LAB_STYLE).unwrap(),
                encode_tagged(b'b', &[0])
            );
        }
        assert!(canonical_cell(CanonicalKind::Boolean, &json!(2), &QUERY_LAB_STYLE).is_err());

        // Refresh envelope rejects bare hex string and extra keys.
        assert!(canonical_cell(CanonicalKind::Binary, &json!("00ff"), &REFRESH_STYLE).is_err());
        assert!(canonical_cell(
            CanonicalKind::Binary,
            &json!({TEST_BIN_KEY: "00ff", "extra": 1}),
            &REFRESH_STYLE
        )
        .is_err());
        assert_eq!(
            canonical_cell(
                CanonicalKind::Binary,
                &json!({TEST_BIN_KEY: "00ff"}),
                &REFRESH_STYLE
            )
            .unwrap(),
            encode_tagged(b'b', &[0x00, 0xff])
        );

        // Query Lab plain hex decodes raw bytes and rejects non-hex.
        assert_eq!(
            canonical_cell(CanonicalKind::Binary, &json!("00ff"), &QUERY_LAB_STYLE).unwrap(),
            encode_tagged(b'b', &[0x00, 0xff])
        );
        assert!(canonical_cell(CanonicalKind::Binary, &json!("zz"), &QUERY_LAB_STYLE).is_err());
    }

    #[test]
    fn length_prefixed_hashing_distinguishes_splits() {
        let mut h1 = Sha256::new();
        update_len_prefixed(&mut h1, b"ab");
        update_len_prefixed(&mut h1, b"c");

        let mut h2 = Sha256::new();
        update_len_prefixed(&mut h2, b"a");
        update_len_prefixed(&mut h2, b"bc");

        assert_ne!(h1.finalize(), h2.finalize());
    }
}
