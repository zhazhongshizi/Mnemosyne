use mnemosyne_protocol::memory::MemoryContent;

/// Byte length of the v1 logical revision encoding. Only lengths are needed
/// for the budget, so the server does not allocate a second copy of the text.
pub(super) fn logical_bytes(
    content: &MemoryContent,
    reason: Option<&str>,
    references: usize,
    cas: bool,
) -> u32 {
    fn text(value: &str) -> usize {
        4 + value.len()
    }
    fn optional(value: Option<&str>) -> usize {
        1 + value.map_or(0, text)
    }

    let header = 6; // MNW, version, operation, kind.
    let tags = 2 + content.tags.iter().map(|tag| text(tag)).sum::<usize>();
    let references = 2 + references * 24; // UUID and big-endian revision per reference.
    let target = 1 + 24 * usize::from(cas);
    // The protocol limits all text fields and list lengths before this calculation.
    (header
        + text(&content.title)
        + text(&content.body)
        + tags
        + optional(content.evidence_ref.as_deref())
        + optional(reason)
        + references
        + target) as u32
}
