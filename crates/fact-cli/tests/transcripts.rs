//! End-to-end transcripts of the `fact` binary (`tests/cmd/`). Update them with
//! `TRYCMD=overwrite cargo test --workspace`, then read every changed file.

#[test]
fn transcripts() {
    trycmd::TestCases::new()
        .case("tests/cmd/*.trycmd")
        .case("tests/cmd/*.toml");
}
