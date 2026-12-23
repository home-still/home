pub mod layout;
pub mod table_structure;

use anyhow::Result;
use ort::ep::CPU;
use ort::session::builder::SessionBuilder;

/// Run a session on the processor and give its working memory back after
/// each page.
///
/// By default ONNX Runtime takes it from an arena that doubles whenever a
/// page needs more than it holds (32, 64, ... 512 MB) and returns none of it
/// while the process lives: 5.9 GB after one paper of 16 pages, 1.8 GB
/// without it, at the same speed. Planned memory (the memory pattern) is of
/// use only when every input has one size, and tables come in every size.
pub(crate) fn on_cpu(builder: SessionBuilder) -> Result<SessionBuilder> {
    builder
        .with_execution_providers([CPU::default().with_arena_allocator(false).build()])
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .with_memory_pattern(false)
        .map_err(|e| anyhow::anyhow!("{e}"))
}
