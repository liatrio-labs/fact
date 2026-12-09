//! The `mw init` wizard, driven through a real terminal. `script` gives mw a pty, so the
//! prompts draw as they do for a person, and the keys are typed as a person would type them.
#![cfg(target_os = "linux")]
#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "clippy.toml exempts test functions only; these are helpers of tests"
)]

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use assert_cmd::Command as Cmd;
use predicates::prelude::*;

const ENTER: &str = "\r";
const DOWN: &str = "\x1b[B";
const CTRL_C: &str = "\x03";

const PIPELINE: &str = "Which pipeline";
const CODER: &str = "Which agent should";
const LABEL: &str = "Which label starts the factory?";
const ALL_FLAGS: &str = "--template minimal --agent claude --intake-label go";

fn project(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("wizard-{name}"));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(dir.join(".git")).expect("project directory");
    fs::write(
        dir.join(".git/config"),
        "[remote \"origin\"]\n\turl = git@github.com:acme/web.git\n",
    )
    .expect("git config");
    dir
}

struct Ran {
    code: i32,
    output: String,
}

/// Runs `mw init` with `extra` flags on a terminal. Each step waits until the screen shows
/// the first text, then types the second, so no key arrives before its prompt can read it.
fn wizard(dir: &Path, extra: &str, steps: &[(&str, &[&str])]) -> Ran {
    let mw = assert_cmd::cargo::cargo_bin!("mw");
    let line = format!("{} init {extra}", mw.display());
    let mut child = Command::new("script")
        .args(["-qefc", &line, "/dev/null"])
        .current_dir(dir)
        .env_remove("CI")
        .env_remove("MW_NO_INPUT")
        .env_remove("MW_REPO")
        .env("MW_OFFLINE", "1")
        .env("TERM", "xterm")
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("script starts");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = child.stdout.take().expect("stdout");
    let (sender, screen) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut buffer = [0_u8; 4096];
        while let Ok(count) = stdout.read(&mut buffer) {
            if count == 0 || sender.send(buffer[..count].to_vec()).is_err() {
                break;
            }
        }
    });

    let mut output = String::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut read_until = |output: &mut String, until: &str| -> bool {
        while !output.contains(until) {
            let left = deadline.saturating_duration_since(Instant::now());
            match screen.recv_timeout(left) {
                Ok(bytes) => output.push_str(&String::from_utf8_lossy(&bytes)),
                Err(mpsc::RecvTimeoutError::Disconnected) => return false,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    child.kill().ok();
                    panic!("waited for {until:?}, but the screen shows:\n{output}");
                }
            }
        }
        true
    };
    for (waits_for, keys) in steps {
        assert!(
            read_until(&mut output, waits_for),
            "mw ended before it showed {waits_for:?}:\n{output}"
        );
        for key in *keys {
            thread::sleep(Duration::from_millis(100));
            stdin.write_all(key.as_bytes()).expect("key");
            stdin.flush().expect("flush");
        }
    }
    read_until(&mut output, "\u{0}until the end");
    drop(stdin);
    let status = child.wait().expect("script exits");
    reader.join().expect("reader");
    Ran {
        code: status.code().unwrap_or(-1),
        output,
    }
}

/// Replays a terminal byte stream onto a screen and returns the text a person sees once every
/// redraw has finished. It handles only the sequences that the wizard emits, and panics on any
/// other, so a new sequence cannot leave stray text in a recorded session.
fn screen(raw: &str) -> String {
    fn reach(rows: &mut Vec<Vec<char>>, row: usize) {
        while rows.len() <= row {
            rows.push(Vec::new());
        }
    }

    let mut rows: Vec<Vec<char>> = vec![Vec::new()];
    let (mut row, mut col) = (0_usize, 0_usize);
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                assert_eq!(chars.next(), Some('['), "unsupported escape in {raw:?}");
                let mut params = String::new();
                while let Some(next) =
                    chars.next_if(|n| n.is_ascii_digit() || *n == '?' || *n == ';')
                {
                    params.push(next);
                }
                let last = chars.next().expect("a final byte after the escape");
                let count = params.parse::<usize>().unwrap_or(1);
                match (params.as_str(), last) {
                    ("?25", 'h' | 'l') => {}
                    (_, 'A') => row = row.saturating_sub(count),
                    (_, 'B') => {
                        row += count;
                        reach(&mut rows, row);
                    }
                    ("2", 'K') => rows[row].clear(),
                    _ => panic!("unsupported sequence ESC[{params}{last}"),
                }
            }
            '\r' => col = 0,
            '\n' => {
                row += 1;
                col = 0;
                reach(&mut rows, row);
            }
            _ => {
                let line = &mut rows[row];
                if col < line.len() {
                    line[col] = c;
                } else {
                    line.resize(col, ' ');
                    line.push(c);
                }
                col += 1;
            }
        }
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|line| line.iter().collect::<String>().trim_end().to_owned())
        .collect();
    lines.join("\n").trim_end().to_owned() + "\n"
}

fn validates(dir: &Path) {
    Cmd::new(assert_cmd::cargo::cargo_bin!("mw"))
        .args(["validate", "--strict"])
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("PATH", "")
        .current_dir(dir)
        .assert()
        .success()
        .stdout(predicate::str::starts_with(
            "validate: 0 errors, 0 warnings in ",
        ));
}

#[test]
fn the_defaults_write_the_recommended_pipeline() {
    let dir = project("defaults");
    let ran = wizard(
        &dir,
        "",
        &[(PIPELINE, &[ENTER]), (CODER, &[ENTER]), (LABEL, &[ENTER])],
    );
    assert_eq!(ran.code, 0, "{}", ran.output);
    insta::assert_snapshot!("session-defaults", screen(&ran.output));
    for shown in [
        "set up a software factory for acme/web",
        "5 files in .millwright/agents",
        "Next: run `mw validate`, then `mw plan`",
    ] {
        assert!(ran.output.contains(shown), "{shown}\n{}", ran.output);
    }
    let planner = fs::read_to_string(dir.join(".millwright/agents/planner.md")).expect("planner");
    assert!(planner.contains("profile: claude-managed\n"), "{planner}");
    validates(&dir);
}

#[test]
fn arrow_keys_and_typing_choose_a_pipeline_a_coder_and_a_label() {
    let dir = project("choices");
    let ran = wizard(
        &dir,
        "",
        &[
            (PIPELINE, &[DOWN, DOWN, ENTER]),
            (CODER, &[DOWN, DOWN, ENTER]),
            (LABEL, &["s", "h", "i", "p", " ", "i", "t", ENTER]),
        ],
    );
    assert_eq!(ran.code, 0, "{}", ran.output);
    insta::assert_snapshot!("session-arrow-keys-and-typing", screen(&ran.output));
    let agents = dir.join(".millwright/agents");
    assert!(agents.join("coder.md").exists());
    assert!(!agents.join("planner.md").exists());
    let factory = fs::read_to_string(agents.join("_factory.md")).expect("factory file");
    assert!(factory.contains("label: \"ship it\"\n"), "{factory}");
    let coder = fs::read_to_string(agents.join("coder.md")).expect("coder file");
    assert!(coder.contains("profile: cursor\n"), "{coder}");
    validates(&dir);
}

#[test]
fn flags_skip_the_questions_they_answer() {
    let dir = project("flags");
    let ran = wizard(&dir, ALL_FLAGS, &[]);
    assert_eq!(ran.code, 0, "{}", ran.output);
    insta::assert_snapshot!("session-flags-answer-everything", screen(&ran.output));
    assert!(!ran.output.contains("Which"), "{}", ran.output);
    validates(&dir);
}

#[test]
fn ctrl_c_stops_and_writes_nothing() {
    let dir = project("ctrl-c");
    let ran = wizard(&dir, "", &[(PIPELINE, &[CTRL_C])]);
    assert_eq!(ran.code, 130, "{}", ran.output);
    insta::assert_snapshot!("session-ctrl-c-at-the-first-question", screen(&ran.output));
    assert!(ran.output.contains("Nothing was written"), "{}", ran.output);
    assert!(!dir.join(".millwright").exists());
}

#[test]
fn an_edited_file_is_only_overwritten_when_the_person_says_yes() {
    let dir = project("overwrite");
    assert_eq!(wizard(&dir, ALL_FLAGS, &[]).code, 0);
    let coder = dir.join(".millwright/agents/coder.md");
    fs::write(&coder, "mine\n").expect("edit");

    let declined = wizard(&dir, ALL_FLAGS, &[("Overwrite?", &["n"])]);
    assert_eq!(declined.code, 1, "{}", declined.output);
    insta::assert_snapshot!("session-overwrite-declined", screen(&declined.output));
    assert_eq!(fs::read_to_string(&coder).expect("coder"), "mine\n");

    let accepted = wizard(&dir, ALL_FLAGS, &[("Overwrite?", &["y"])]);
    assert_eq!(accepted.code, 0, "{}", accepted.output);
    insta::assert_snapshot!("session-overwrite-accepted", screen(&accepted.output));
    assert_ne!(fs::read_to_string(&coder).expect("coder"), "mine\n");
    validates(&dir);
}

#[test]
fn cursor_as_the_coder_keeps_claude_for_the_other_stages() {
    let dir = project("cursor-standard");
    let ran = wizard(
        &dir,
        "",
        &[
            (PIPELINE, &[ENTER]),
            (CODER, &[DOWN, DOWN, ENTER]),
            (LABEL, &[ENTER]),
        ],
    );
    assert_eq!(ran.code, 0, "{}", ran.output);
    insta::assert_snapshot!("session-cursor-writes-code", screen(&ran.output));
    let agents = dir.join(".millwright/agents");
    let coder = fs::read_to_string(agents.join("coder.md")).expect("coder file");
    let reviewer = fs::read_to_string(agents.join("reviewer.md")).expect("reviewer file");
    assert!(coder.contains("profile: cursor\n"), "{coder}");
    assert!(reviewer.contains("profile: claude-managed\n"), "{reviewer}");
    validates(&dir);
}

#[test]
fn ctrl_c_at_the_overwrite_question_stops_with_130() {
    let dir = project("overwrite-ctrl-c");
    assert_eq!(wizard(&dir, ALL_FLAGS, &[]).code, 0);
    let coder = dir.join(".millwright/agents/coder.md");
    fs::write(&coder, "mine\n").expect("edit");

    let ran = wizard(&dir, ALL_FLAGS, &[("Overwrite?", &[CTRL_C])]);
    assert_eq!(ran.code, 130, "{}", ran.output);
    assert_eq!(fs::read_to_string(&coder).expect("coder"), "mine\n");
}

#[test]
fn the_screen_keeps_only_the_final_text_of_a_redraw() {
    let redrawn = "first\nsecond\n\u{1b}[2A\u{1b}[2Kone\n\u{1b}[2K\u{1b}[1B";
    assert_eq!(screen(redrawn), "one\n");
    assert_eq!(screen("a\r\nb\u{1b}[?25l"), "a\nb\n");
}
