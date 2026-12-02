//! `mw schema`: the JSON Schemas of agent-file and `_factory.md` frontmatter
//! (`docs/specs/0002-agent-files.md`, "Schema generation").

use std::fs;
use std::io::Write;

use millwright_config::schema::{self, Kind};
use millwright_diag::{Diagnostic, codes};

use crate::cli::{SchemaArgs, SchemaKind};
use crate::output::Output;

/// Exit code for a failure that is not a usage error.
const RUNTIME: u8 = 1;

/// Run `mw schema` and return the process exit code.
pub(crate) fn run<O: Write, E: Write>(args: &SchemaArgs, output: &mut Output<O, E>) -> u8 {
    if let Some(dir) = &args.out {
        if let Err(error) = fs::create_dir_all(dir) {
            return failed(
                output,
                format!("could not create `{}`", dir.display()),
                &error,
            );
        }
        for kind in Kind::ALL {
            let path = dir.join(kind.file_name());
            if let Err(error) = fs::write(&path, schema::render(kind)) {
                return failed(
                    output,
                    format!("could not write `{}`", path.display()),
                    &error,
                );
            }
            output.result(&format!("wrote {}", path.display()));
        }
        return 0;
    }
    if let Some(kind) = args.kind {
        let kind = match kind {
            SchemaKind::Agent => Kind::Agent,
            SchemaKind::Factory => Kind::Factory,
        };
        output.result(schema::render(kind).trim_end());
    }
    0
}

fn failed<O: Write, E: Write>(
    output: &mut Output<O, E>,
    message: String,
    error: &std::io::Error,
) -> u8 {
    output.diagnostic(&Diagnostic::new(&codes::MW0003, message).note(error.to_string()));
    RUNTIME
}
