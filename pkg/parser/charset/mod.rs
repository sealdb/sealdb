//! Session charset / collation names used by SET NAMES.
//! Completeness wave: GBK / latin1 encode-decode MVB + collation dispatch.

pub mod collate_0900;
pub mod encoding_gbk;
pub mod encoding_latin1;

/// Charsets accepted by `SET NAMES` / character_set_* (MVB surface).
pub const SUPPORTED_CHARSETS: &[&str] = &["utf8mb4", "utf8", "latin1", "binary", "ascii", "gbk"];

/// Collations accepted by `SET collation_connection` / SHOW COLLATION (MVB surface).
pub const SUPPORTED_COLLATIONS: &[&str] = &[
    "utf8mb4_bin",
    "utf8mb4_general_ci",
    "utf8mb4_unicode_ci",
    "utf8mb4_0900_ai_ci",
    "utf8mb4_0900_bin",
    "utf8mb4_zh_pinyin_tidb_as_cs",
    "utf8_bin",
    "utf8_general_ci",
    "utf8_unicode_ci",
    "latin1_bin",
    "binary",
    "ascii_bin",
    "gbk_bin",
    "gbk_chinese_ci",
];

/// Charsets accepted as a string-literal introducer (`_utf8mb4'…'`).
///
/// TiDB rejects `_gbk'…'` with error 1115 even though `gbk` is a valid table
/// charset, so this set is narrower than [`SUPPORTED_CHARSETS`].
pub const SUPPORTED_INTRODUCERS: &[&str] =
    &["utf8mb4", "utf8", "utf8mb3", "binary", "latin1", "ascii"];

pub fn is_supported_introducer(name: &str) -> bool {
    let lower = name
        .trim_matches(|c| c == '\'' || c == '"' || c == '`')
        .to_ascii_lowercase();
    SUPPORTED_INTRODUCERS.contains(&lower.as_str())
}

/// Collations that exist in TiDB's legacy collation table but are not available
/// with the new collation framework enabled (`utf8mb4_0900_ai_ci`-less builds).
/// TiDB reports these with a different message than a fully unknown name.
pub const LEGACY_UNSUPPORTED_COLLATIONS: &[&str] = &[
    "utf8_roman_ci",
    "utf8mb4_roman_ci",
    "utf8_general_mysql500_ci",
    "utf8mb4_general_mysql500_ci",
    "utf8_esperanto_ci",
    "utf8mb4_esperanto_ci",
];

fn normalized_name(name: &str) -> String {
    name.trim_matches(|c| c == '\'' || c == '"' || c == '`')
        .to_ascii_lowercase()
}

/// The error 1273 TiDB raises for an unusable collation name, or `None` when the
/// name is supported.
///
/// TiDB distinguishes "Unsupported collation when new collation is enabled"
/// (the name is a legacy collation it knows about) from "Unknown collation"
/// (no such collation at all).
pub fn collation_validation_error(name: &str) -> Option<sealdb_errno::Error> {
    let lower = normalized_name(name);
    if is_supported_collation(&lower) {
        return None;
    }
    let message = if LEGACY_UNSUPPORTED_COLLATIONS.contains(&lower.as_str()) {
        format!("Unsupported collation when new collation is enabled: '{lower}'")
    } else {
        format!("Unknown collation: '{lower}'")
    };
    Some(sealdb_errno::Error::new(
        sealdb_errno::ERR_UNKNOWN_COLLATION,
        message,
    ))
}

pub fn is_text_encodable(charset: &str, text: &str) -> bool {
    match normalized_name(charset).as_str() {
        "gbk" => encoding_gbk::decode(&encoding_gbk::encode(text)) == text,
        "ascii" => text.is_ascii(),
        // utf8mb4 / utf8 / latin1 (TiDB keeps latin1 as a UTF-8 nop) / binary.
        _ => true,
    }
}

/// Encode UTF-8 text into `charset` bytes (TiDB `Encoding.Transform` with an
/// `OpEncode`-style operand: every unencodable character becomes `?`).
///
/// `binary` and the UTF-8 charsets pass the UTF-8 bytes through; latin1 is a
/// UTF-8 nop in TiDB for backward compatibility.
pub fn encode_charset(charset: &str, text: &str) -> Vec<u8> {
    match normalized_name(charset).as_str() {
        "gbk" => encoding_gbk::encode(text),
        "ascii" => text
            .chars()
            .map(|ch| if ch.is_ascii() { ch as u8 } else { b'?' })
            .collect(),
        _ => text.as_bytes().to_vec(),
    }
}

/// Decode `charset` bytes into UTF-8 text (TiDB `Encoding.Transform` with
/// `OpDecodeReplace`: each invalid character unit becomes `?`).
pub fn decode_charset(charset: &str, bytes: &[u8]) -> String {
    match normalized_name(charset).as_str() {
        "gbk" => encoding_gbk::decode(bytes),
        "ascii" => bytes
            .iter()
            .map(|b| if b.is_ascii() { *b as char } else { '?' })
            .collect(),
        // utf8mb4 / utf8 / latin1 (UTF-8 nop) / binary.
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Decode the valid prefix of `charset` bytes (TiDB `Encoding.Transform` with
/// `OpDecode`: stop at the first character unit that does not decode, keeping
/// only the UTF-8 text produced before it). `CHAR(… USING cs)` relies on this.
pub fn decode_charset_prefix(charset: &str, bytes: &[u8]) -> String {
    match normalized_name(charset).as_str() {
        "gbk" => encoding_gbk::decode_prefix(bytes),
        "ascii" => bytes
            .iter()
            .take_while(|byte| byte.is_ascii())
            .map(|byte| *byte as char)
            .collect(),
        "latin1" | "binary" => String::from_utf8_lossy(bytes).into_owned(),
        // UTF-8 keeps the bytes before the first invalid sequence.
        _ => match std::str::from_utf8(bytes) {
            Ok(text) => text.to_string(),
            Err(err) => String::from_utf8_lossy(&bytes[..err.valid_up_to()]).into_owned(),
        },
    }
}

/// Whether every character of `text` is representable in `charset` (TiDB
/// `Encoding.IsValid` on the UTF-8 side).
pub fn charset_text_is_valid(charset: &str, text: &str) -> bool {
    match normalized_name(charset).as_str() {
        "gbk" => text.chars().all(encoding_gbk::char_is_representable),
        "ascii" => text.is_ascii(),
        _ => true,
    }
}

/// Replace every character not representable in `charset` with `?` (TiDB
/// `OpReplaceNoErr` on the UTF-8 side). Used by `CONVERT(expr USING cs)`.
pub fn replace_unrepresentable(charset: &str, text: &str) -> String {
    match normalized_name(charset).as_str() {
        "gbk" => text
            .chars()
            .map(|ch| {
                if encoding_gbk::char_is_representable(ch) {
                    ch
                } else {
                    '?'
                }
            })
            .collect(),
        "ascii" => text
            .chars()
            .map(|ch| if ch.is_ascii() { ch } else { '?' })
            .collect(),
        _ => text.to_string(),
    }
}

/// Strict validity check for `charset` bytes (TiDB `Encoding.Transform` with
/// `OpDecode`, i.e. *without* replacement). Used by the 3854 "Cannot convert
/// string" path when a binary value is coerced into a character charset.
pub fn charset_bytes_are_valid(charset: &str, bytes: &[u8]) -> bool {
    match normalized_name(charset).as_str() {
        "gbk" => encoding_gbk::is_valid(bytes),
        "ascii" => bytes.iter().all(u8::is_ascii),
        "latin1" | "binary" => true,
        // utf8mb4 / utf8 / utf8mb3 (and the UTF-8 passthrough default).
        _ => std::str::from_utf8(bytes).is_ok(),
    }
}

/// Whether `charset` is one of the UTF-8 flavours (`utf8` / `utf8mb3` /
/// `utf8mb4`), including the empty / `NULL` marker.
pub fn is_utf8_charset(charset: &str) -> bool {
    matches!(
        normalized_name(charset).as_str(),
        "" | "utf8" | "utf8mb3" | "utf8mb4"
    )
}

pub fn is_supported_charset(name: &str) -> bool {
    let lower = name
        .trim_matches(|c| c == '\'' || c == '"')
        .to_ascii_lowercase();
    SUPPORTED_CHARSETS.contains(&lower.as_str())
}

pub fn is_supported_collation(name: &str) -> bool {
    let lower = name
        .trim_matches(|c| c == '\'' || c == '"')
        .to_ascii_lowercase();
    SUPPORTED_COLLATIONS.contains(&lower.as_str())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Collation {
    pub name: String,
    pub charset: String,
    pub ci: bool,
    /// True for `utf8mb4_unicode_ci` / `utf8_unicode_ci` (UCA weight path).
    pub unicode: bool,
}

impl Collation {
    pub fn bin() -> Self {
        Self {
            name: "utf8mb4_bin".to_string(),
            charset: "utf8mb4".to_string(),
            ci: false,
            unicode: false,
        }
    }

    /// Default binary collation for a charset name (`SET NAMES gbk` → `gbk_bin`).
    pub fn default_for_charset(charset: &str) -> Self {
        let charset = charset
            .trim_matches(|c| c == '\'' || c == '"')
            .to_ascii_lowercase();
        let name = match charset.as_str() {
            // TiDB keeps `gbk_chinese_ci` as the charset default (and thus the
            // collation `SET NAMES gbk` installs); table defaults use it too.
            "gbk" => "gbk_chinese_ci",
            "latin1" => "latin1_bin",
            "utf8" => "utf8_bin",
            "ascii" => "ascii_bin",
            "binary" => "binary",
            "utf8mb4" => "utf8mb4_bin",
            other => {
                return Self::parse(&format!("{other}_bin"));
            }
        };
        Self::parse(name)
    }

    pub fn parse(name: &str) -> Self {
        let lower = name
            .trim_matches(|c| c == '\'' || c == '"')
            .to_ascii_lowercase();
        let unicode = lower.contains("unicode");
        let ci = unicode
            || lower.ends_with("_ci")
            || lower == "utf8mb4_general_ci"
            || lower == "utf8_general_ci"
            || lower == "gbk_chinese_ci";
        let charset = if lower.starts_with("utf8mb4") {
            "utf8mb4"
        } else if lower.starts_with("utf8") {
            "utf8"
        } else if lower.starts_with("latin1") {
            "latin1"
        } else if lower.starts_with("ascii") {
            "ascii"
        } else if lower.starts_with("binary") {
            "binary"
        } else if lower.starts_with("gbk") {
            "gbk"
        } else {
            "utf8mb4"
        };
        Self {
            name: lower,
            charset: charset.to_string(),
            ci,
            unicode,
        }
    }
}
