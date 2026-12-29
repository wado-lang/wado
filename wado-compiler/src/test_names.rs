//! Encoding of the `org.wado-lang.test-names` custom section. A CM export name
//! must be ASCII kebab-case, so `test-0-hello-world` is a lossy rendering of
//! `test "Hello, World!"`; codegen writes this section mapping each export name
//! back to the faithful one for `wado test` to label results with, and to the
//! component imports the test may call. Writer and reader both depend on this
//! module, so the wire format lives in one place.
//!
//! Integers are little-endian `u32` and strings length-prefixed UTF-8: a `count`
//! followed by that many `(export_name, has_name, name, import_count, import…)`
//! records, where a `0` `has_name` marks an unnamed test and leaves `name_len`
//! zero.

/// Name of the custom section embedded in test-world components.
pub const SECTION_NAME: &str = "org.wado-lang.test-names";

/// What the section says of one test export.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TestEntry {
    pub export_name: String,
    /// The name as the source writes it; `None` for an unnamed test.
    pub original_name: Option<String>,
    /// The component imports that running the test may call.
    pub imports: Vec<String>,
}

/// Encode `entries` into the section payload.
pub fn encode(entries: &[TestEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    push_len(&mut out, entries.len());
    for entry in entries {
        push_str(&mut out, &entry.export_name);
        out.push(u8::from(entry.original_name.is_some()));
        push_str(&mut out, entry.original_name.as_deref().unwrap_or(""));
        push_len(&mut out, entry.imports.len());
        for import in &entry.imports {
            push_str(&mut out, import);
        }
    }
    out
}

/// Decode a section payload.
///
/// Returns `None` if the bytes are truncated or otherwise malformed, so the
/// caller can treat a corrupt section as "no name information" rather than
/// crashing.
pub fn decode(data: &[u8]) -> Option<Vec<TestEntry>> {
    let mut cursor = Cursor { data, pos: 0 };
    let count = cursor.read_u32()? as usize;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let export_name = cursor.read_str()?;
        let has_name = cursor.read_u8()?;
        let name = cursor.read_str()?;
        let import_count = cursor.read_u32()?;
        let imports = (0..import_count)
            .map(|_| cursor.read_str())
            .collect::<Option<Vec<String>>>()?;
        entries.push(TestEntry {
            export_name,
            original_name: (has_name == 1).then_some(name),
            imports,
        });
    }
    Some(entries)
}

/// Find and decode the `org.wado-lang.test-names` custom section in a component binary.
///
/// Returns `None` when the section is absent or malformed. Callers that expect
/// the section (test-world components) should treat `None` as "no name
/// information available" for whichever tests they were looking up.
pub fn read_from_component(component_bytes: &[u8]) -> Option<Vec<TestEntry>> {
    for payload in wasmparser::Parser::new(0).parse_all(component_bytes) {
        if let Ok(wasmparser::Payload::CustomSection(reader)) = payload
            && reader.name() == SECTION_NAME
        {
            return decode(reader.data());
        }
    }
    None
}

fn push_len(out: &mut Vec<u8>, len: usize) {
    out.extend_from_slice(&(len as u32).to_le_bytes());
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    push_len(out, s.len());
    out.extend_from_slice(s.as_bytes());
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn read_u8(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn read_u32(&mut self) -> Option<u32> {
        let bytes = self.data.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    }

    fn read_str(&mut self) -> Option<String> {
        let len = self.read_u32()? as usize;
        let bytes = self.data.get(self.pos..self.pos + len)?;
        self.pos += len;
        String::from_utf8(bytes.to_vec()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_named_and_unnamed() {
        let entry = |export: &str, name: Option<&str>, imports: &[&str]| TestEntry {
            export_name: export.to_string(),
            original_name: name.map(str::to_string),
            imports: imports.iter().map(ToString::to_string).collect(),
        };
        let entries = [
            entry("test-0-hello-world", Some("Hello, World!"), &[]),
            entry("test-1", None, &["wasi:cli/stdout@0.3.0"]),
            entry("test-2-cafe", Some("café résumé"), &["a:b/c", "d:e/f"]),
            entry("test-3", Some("日本語のテスト ok"), &[]),
        ];
        assert_eq!(decode(&encode(&entries)).as_deref(), Some(&entries[..]));
    }

    #[test]
    fn empty_section_round_trips() {
        assert_eq!(decode(&encode(&[])), Some(vec![]));
    }

    #[test]
    fn truncated_payload_is_rejected() {
        assert_eq!(decode(&[1, 0, 0]), None); // count claims 1 but no entry follows
    }
}
