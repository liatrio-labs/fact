//! `mw export ofs`: translate a millwright factory directory into an Open Factory Spec (OFS)
//! v0.1 directory (`docs/specs/0011-open-factory-spec.md`).

use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use millwright_config::ofs::{ExportOptions, export};
use millwright_config::resolve_with;
use millwright_diag::{Diagnostic, codes};
use serde::Serialize;

use crate::cli::{ExportCommand, ExportOfsArgs, GlobalArgs};
use crate::output::Output;
use crate::validate;

/// Exit code for an invalid factory directory (spec 0003, exit code 3).
const INVALID_DIRECTORY: u8 = 3;

/// Dispatch `mw export <format>`.
pub(crate) fn run<O: Write, E: Write>(
    command: &ExportCommand,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    match command {
        ExportCommand::Ofs(args) => run_ofs(args, global, output),
    }
}

fn run_ofs<O: Write, E: Write>(
    args: &ExportOfsArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    let (_label, files) = match validate::discover(global) {
        Ok(found) => found,
        Err((_, diagnostic)) => {
            output.diagnostic(&diagnostic);
            return INVALID_DIRECTORY;
        }
    };

    let resolved = resolve_with(&files, &validate::lint_context(None));
    for finding in &resolved.report.findings {
        output.diagnostic(finding);
    }
    if resolved.report.errors() > 0 {
        return INVALID_DIRECTORY;
    }

    let options = ExportOptions {
        repo: global.repo.clone(),
    };
    let exported = match export(&files, &resolved, &options) {
        Ok(exported) => exported,
        Err(error) => {
            output.diagnostic(&Diagnostic::new(
                &codes::MW0003,
                format!("could not export factory to OFS: {error}"),
            ));
            return 1;
        }
    };

    let out_dir = resolve_out_dir(global.directory.as_deref(), &args.out);
    if let Err(code) = prepare_out_dir(&out_dir, args.force, output) {
        return code;
    }

    for file in &exported.files {
        let dest = out_dir.join(&file.path);
        if let Some(parent) = dest.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0003,
                    format!("could not create directory `{}`", parent.display()),
                )
                .note(error.to_string()),
            );
            return 1;
        }
        if let Err(error) = fs::write(&dest, &file.content) {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0003,
                    format!("could not write `{}`", dest.display()),
                )
                .note(error.to_string()),
            );
            return 1;
        }
    }

    if global.json {
        let doc = ExportJson {
            schema: "mw.export.ofs/v1",
            mw_version: env!("CARGO_PKG_VERSION"),
            out: out_dir.display().to_string(),
            factory_name: &exported.summary.factory_name,
            ofs_schema_version: exported.summary.ofs_schema_version,
            ofs_source_commit: exported.summary.ofs_source_commit,
            workers: exported.summary.workers,
            stages: exported.summary.stages,
            automations: exported.summary.automations,
            files: &exported.summary.files,
            extension_mapped: &exported.summary.extension_mapped,
            lost_semantics: &exported.summary.lost_semantics,
        };
        match serde_json::to_string_pretty(&doc) {
            Ok(text) => output.result(&text),
            Err(error) => {
                output.diagnostic(
                    &Diagnostic::new(&codes::MW0003, "could not serialize export summary as JSON")
                        .note(error.to_string()),
                );
                return 1;
            }
        }
    } else if !global.quiet {
        output.result(&render_human(&out_dir, &exported.summary));
    }

    0
}

fn resolve_out_dir(base: Option<&Path>, out: &Path) -> PathBuf {
    if out.is_absolute() {
        out.to_path_buf()
    } else if let Some(base) = base {
        base.join(out)
    } else {
        out.to_path_buf()
    }
}

fn prepare_out_dir<O: Write, E: Write>(
    out_dir: &Path,
    force: bool,
    output: &mut Output<O, E>,
) -> Result<(), u8> {
    if out_dir.exists() {
        let mut entries = fs::read_dir(out_dir).map_err(|error| {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0003,
                    format!("could not read output directory `{}`", out_dir.display()),
                )
                .note(error.to_string()),
            );
            1u8
        })?;
        if entries.next().is_some() && !force {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0003,
                    format!(
                        "output directory `{}` already exists and is not empty",
                        out_dir.display()
                    ),
                )
                .help(
                    "pass `--force` to overwrite existing files, or choose a new `--out` directory",
                ),
            );
            return Err(1);
        }
    } else if let Err(error) = fs::create_dir_all(out_dir) {
        output.diagnostic(
            &Diagnostic::new(
                &codes::MW0003,
                format!("could not create output directory `{}`", out_dir.display()),
            )
            .note(error.to_string()),
        );
        return Err(1);
    }
    Ok(())
}

fn render_human(out_dir: &Path, summary: &millwright_config::ofs::ExportSummary) -> String {
    let mut text = String::new();
    let _ = writeln!(
        text,
        "Exported `{}` to {} (OFS {}, commit {})",
        summary.factory_name,
        out_dir.display(),
        summary.ofs_schema_version,
        &summary.ofs_source_commit[..7],
    );
    let _ = writeln!(
        text,
        "  files: {} ({} workers, {} stages, {} automations)",
        summary.files.len(),
        summary.workers,
        summary.stages,
        summary.automations,
    );
    if !summary.extension_mapped.is_empty() {
        let _ = writeln!(text, "  x-millwright extensions:");
        for item in &summary.extension_mapped {
            let _ = writeln!(text, "    - {item}");
        }
    }
    if !summary.lost_semantics.is_empty() {
        let _ = writeln!(text, "  not enforced by generic OFS runtimes:");
        for item in &summary.lost_semantics {
            let _ = writeln!(text, "    - {item}");
        }
    }
    text.trim_end().to_owned()
}

#[derive(Debug, Serialize)]
struct ExportJson<'a> {
    schema: &'static str,
    mw_version: &'static str,
    out: String,
    factory_name: &'a str,
    ofs_schema_version: &'static str,
    ofs_source_commit: &'static str,
    workers: usize,
    stages: usize,
    automations: usize,
    files: &'a [String],
    extension_mapped: &'a [String],
    lost_semantics: &'a [String],
}
