//! The approval helper on its own, so the tests can start it.

fn main() -> anyhow::Result<()> {
    switchyard_core::approval::run_helper()
}
