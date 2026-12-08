//! Local stdio entry point packaged in the Windows Claude Desktop extension.
//! PATH: src/bin/kinetic-claude.rs
//! CONSUMED BY: packaging/claude/manifest.json
fn main() {
    #[cfg(windows)]
    if kinetic_pdf::mcp::run_stdio().is_ok() { return; }
    std::process::exit(1);
}
