//! Reads the custom sections the compiler embeds in a component.

use wasmparser::{Parser, Payload};

/// The payload of the first custom section named `name` in `component`.
pub(crate) fn find<'a>(component: &'a [u8], name: &str) -> Option<&'a [u8]> {
    Parser::new(0)
        .parse_all(component)
        .find_map(|payload| match payload {
            Ok(Payload::CustomSection(section)) if section.name() == name => Some(section.data()),
            _ => None,
        })
}
