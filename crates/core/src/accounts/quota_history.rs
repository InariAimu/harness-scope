//! Derived measurement boundaries; original quota observations stay unchanged.
// Codex can report the same deadline one second apart on successive refreshes.
pub(super) fn same_codex_reset(a: i64, b: i64) -> bool {
    a.abs_diff(b) <= 1
}
