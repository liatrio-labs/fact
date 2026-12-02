//! Keeps snapshot review working in CI before the first real snapshots exist.
//! Delete this file when the diagnostics crate adds its renderer snapshots.

#[test]
fn placeholder_snapshot() {
    insta::assert_snapshot!("mw: pre-alpha, no commands yet");
}
