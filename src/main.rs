use std::{collections::{BTreeMap, BTreeSet}, env, fs, path::Path, process::ExitCode};

use kyogo::{Error, ObjectId, Store};
use kyogo::correspondence::{Correspondence, Evidence, GroupRevision, ReviewBasis, ReviewContext, SyntheticInput};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const USAGE: &str = "\
Usage: kyogo [--root DIR] COMMAND
  revise REVISION.json OPERATION [HEAD]
  status GROUP REVIEW.json
  diff GROUP REVIEW.json
  prepare GROUP REVIEW.json
  confirm GROUP OPERATION BASIS.json REVIEW.json EVIDENCE.json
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
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    input: SyntheticInput,
    context: ReviewContext,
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
            let review: Review = load(file)?;
            let status = domain.status(group, &review.input, &review.context)?;
            if cmd == "status" {
                output(&status)
            } else {
                let diffs: BTreeMap<_, _> = status.heads.into_iter().map(|(id, head)| (id, head.diff)).collect();
                output(&diffs)
            }
        }
        [cmd, group, file] if cmd == "prepare" => {
            let review: Review = load(file)?;
            output(&domain.prepare(group, &review.input, &review.context)?)
        }
        [cmd, group, operation, basis, review, evidence] if cmd == "confirm" => {
            let expected: ReviewBasis = load(basis)?;
            let review: Review = load(review)?;
            let evidence: Evidence = load(evidence)?;
            output(&domain.confirm(group, operation, &expected, &review.input, &review.context, &evidence)?)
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
