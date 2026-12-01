use std::{collections::{BTreeMap, BTreeSet}, env, fs, path::Path, process::ExitCode};

use kyogo::{Error, ObjectId, Store};
use kyogo::correspondence::{Correspondence, Evidence, GroupRevision, RenameOutcome, RenameReviewReason, ReviewBasis, ReviewContext, ReviewSources, ScopedRename, SyntheticInput};
use kyogo::correspondence::lean::{self, BuildReceipt, LeanError, LeanRegistration, LeanToolchain};
use kyogo::correspondence::tex::{self, TexInput, TexRegistration};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const USAGE: &str = "\
Usage: kyogo [--root DIR] COMMAND
  revise REVISION.json OPERATION [HEAD]
  status GROUP REVIEW.json
  diff GROUP REVIEW.json
  tex-scan REGISTRATION.json
  lean-build TOOLCHAIN_DIR
  lean-scan TOOLCHAIN_DIR BUILD.json REGISTRATION.json
  prepare GROUP REVIEW.json
  confirm GROUP OPERATION BASIS.json REVIEW.json EVIDENCE.json
  confirm-rename GROUP OPERATION BASIS.json REVIEW.json RENAMES.json
  resolve GROUP OPERATION SELECTED_HEAD HEAD HEAD [HEAD ...]
  snapshot SNAPSHOT_ID
  verify [--domain]";

#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error("{USAGE}")]
    Usage,
    #[error("{path}: {source}")]
    Read { path: String, source: std::io::Error },
    #[error("{path}: {source}")]
    Json { path: String, source: serde_json::Error },
    #[error(transparent)]
    Output(#[from] serde_json::Error),
    #[error(transparent)]
    Store(#[from] Error),
    #[error(transparent)]
    Lean(#[from] LeanError),
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Review {
    Synthetic { input: SyntheticInput, context: ReviewContext },
    Tex { tex: TexInput, context: ReviewContext },
    Native { sources: ReviewSources, context: ReviewContext },
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(match &error {
                CliError::Usage | CliError::Json { .. } => 2,
                CliError::Read { .. } | CliError::Output(_) => 5,
                CliError::Store(error) => exit_status(error),
                CliError::Lean(error) => match error {
                    LeanError::Registration(_) => 2,
                    LeanError::Stale(_) => 3,
                    LeanError::Unsupported(_) | LeanError::UnknownDeclaration(_) | LeanError::Process { .. } => 4,
                    LeanError::Io { .. } | LeanError::Protocol(_) => 5,
                },
            })
        }
    }
}

fn run(args: &[String]) -> Result<(), CliError> {
    let (root, args) = match args {
        [flag, root, rest @ ..] if flag == "--root" => (Path::new(root), rest),
        _ => (Path::new("."), args),
    };
    let store = Store::new(root);
    let domain = Correspondence::new(&store);
    match args {
        [cmd] if cmd == "--help" || cmd == "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        [cmd, file, operation, expected @ ..] if cmd == "revise" && expected.len() <= 1 => {
            let revision: GroupRevision = load(file)?;
            output(&domain.revise(operation, &heads(expected)?, &revision)?)
        }
        [cmd, group, file] if cmd == "status" || cmd == "diff" => {
            let status = match load::<Review>(file)? {
                Review::Synthetic { input, context } => domain.status(group, &input, &context)?,
                Review::Tex { tex, context } => domain.status_tex(group, root, &tex, &context)?,
                Review::Native { sources, context } => domain.status_sources(group, root, &sources, &context)?,
            };
            if cmd == "status" {
                output(&status)
            } else {
                let diffs: BTreeMap<_, _> = status.heads.into_iter().map(|(id, head)| (id, head.diff)).collect();
                output(&diffs)
            }
        }
        [cmd, group, file] if cmd == "prepare" => {
            let basis = match load::<Review>(file)? {
                Review::Synthetic { input, context } => domain.prepare(group, &input, &context)?,
                Review::Tex { tex, context } => domain.prepare_tex(group, root, &tex, &context)?,
                Review::Native { sources, context } => domain.prepare_sources(group, root, &sources, &context)?,
            };
            output(&basis)
        }
        [cmd, toolchain] if cmd == "lean-build" => {
            let toolchain = LeanToolchain::open(Path::new(toolchain))?;
            output(&lean::build(root, &toolchain)?)
        }
        [cmd, toolchain, receipt, registration] if cmd == "lean-scan" => {
            let toolchain = LeanToolchain::open(Path::new(toolchain))?;
            let receipt: BuildReceipt = load(receipt)?;
            let registration: LeanRegistration = load(registration)?;
            output(&lean::observe(root, &toolchain, &receipt, &registration)?)
        }
        [cmd, file] if cmd == "tex-scan" => {
            let registration: TexRegistration = load(file)?;
            output(&tex::observe(root, &registration)?)
        }
        [cmd, group, operation, basis, review, evidence] if cmd == "confirm" => {
            let expected: ReviewBasis = load(basis)?;
            let evidence: Evidence = load(evidence)?;
            let receipt = match load::<Review>(review)? {
                Review::Synthetic { input, context } => domain.confirm(group, operation, &expected, &input, &context, &evidence)?,
                Review::Tex { tex, context } => domain.confirm_tex(group, operation, &expected, root, &tex, &context, &evidence)?,
                Review::Native { sources, context } => domain.confirm_sources(group, operation, &expected, root, &sources, &context, &evidence)?,
            };
            output(&receipt)
        }
        [cmd, group, operation, basis, review, renames] if cmd == "confirm-rename" => {
            let expected: ReviewBasis = load(basis)?;
            let permitted: Vec<ScopedRename> = load(renames)?;
            let outcome = match load::<Review>(review)? {
                Review::Synthetic { .. } => RenameOutcome::NeedsReview {
                    reason: RenameReviewReason::UnverifiedAdapter,
                },
                Review::Tex { tex, context } => {
                    domain.confirm_tex_rename(group, operation, &expected, root, &tex, &context, &permitted)?
                }
                Review::Native { sources, context } => {
                    domain.confirm_sources_rename(group, operation, &expected, root, &sources, &context, &permitted)?
                }
            };
            output(&outcome)
        }
        [cmd, group, operation, selected, expected @ ..] if cmd == "resolve" && expected.len() >= 2 => {
            output(&domain.resolve(group, operation, &heads(expected)?, selected.parse()?)?)
        }
        [cmd, id] if cmd == "snapshot" => {
            let (snapshot, raw) = domain.snapshot(id.parse()?)?;
            output(&serde_json::json!({ "snapshot": snapshot, "raw": raw }))
        }
        [cmd] if cmd == "verify" => {
            let inventory = store.verify()?;
            output(&serde_json::json!({ "objects": inventory.objects().len(), "bytes": inventory.total_bytes() }))
        }
        [cmd, flag] if cmd == "verify" && flag == "--domain" => {
            output(&serde_json::json!({ "group_events": domain.replay()?.len() }))
        }
        _ => Err(CliError::Usage),
    }
}

fn load<T: DeserializeOwned>(path: &str) -> Result<T, CliError> {
    let bytes = fs::read(path).map_err(|source| CliError::Read { path: path.into(), source })?;
    serde_json::from_slice(&bytes).map_err(|source| CliError::Json { path: path.into(), source })
}

fn heads(args: &[String]) -> Result<BTreeSet<ObjectId>, CliError> {
    let ids: BTreeSet<_> = args.iter().map(|value| value.parse()).collect::<kyogo::Result<_>>()?;
    if ids.len() != args.len() {
        return Err(CliError::Usage);
    }
    Ok(ids)
}

fn output<T: Serialize>(value: &T) -> Result<(), CliError> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn exit_status(error: &Error) -> u8 {
    match error {
        Error::Object { source, .. } => exit_status(source),
        Error::StaleParents { .. } | Error::StaleBasis(_) | Error::GroupConflict { .. } => 3,
        Error::Unsupported { .. } | Error::SchemaRequired(_) => 4,
        Error::Io { .. } | Error::AddressConflict(_) => 5,
        _ => 2,
    }
}
