use std::{collections::{BTreeMap, BTreeSet}, env, fs, io::{self, Read, Write}, path::Path, process::ExitCode};

use kyogo::{Error, MAX_RECORD_BYTES, ObjectId, Store};
use kyogo::migration::{self, V3State};
use kyogo::correspondence::{Correspondence, Evidence, GroupRevision, RenameOutcome, RenameReviewReason, ReviewBasis, ReviewContext, ReviewObservation, ReviewSources, ScopedRename, SyntheticInput};
use kyogo::correspondence::lean::{self, BuildReceipt, LeanError, LeanRegistration, LeanToolchain};
use kyogo::correspondence::yumark;
use kyogo::correspondence::tex::{self, TexInput, TexRegistration};
use kyogo::correspondence::review::{AuthorDecision, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES,
    ReviewOptions, ReviewPlan, ReviewRequestV1, ReviewResponseV1};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const USAGE: &str = "\
Usage: kyogo [--root DIR] COMMAND
  revise REVISION.json OPERATION [HEAD]
  status GROUP REVIEW.json
  diff GROUP REVIEW.json
  tex-scan REGISTRATION.json
  yumark-scan ORIGINAL.tex DRAFT.yu DRAFT.yu.map.json [--units PAIR.json]
  yumark-diff ORIGINAL.tex EDITED.yu DRAFT.yu.map.json [--units PAIR.json]
  import-tojihimo-v3 ARTIFACT OPERATION MAP.json PATCH.json [HEAD ...]
  read-tojihimo-v3 RECEIPT
  lean-build TOOLCHAIN_DIR
  lean-scan TOOLCHAIN_DIR BUILD.json REGISTRATION.json
  prepare GROUP REVIEW.json
  confirm GROUP OPERATION BASIS.json REVIEW.json EVIDENCE.json
  confirm-rename GROUP OPERATION BASIS.json REVIEW.json RENAMES.json
  review GROUP --plan REVIEW.json OPTIONS.json
  review GROUP --emit-request REVIEW.json OPTIONS.json
  review GROUP --apply-response OPERATION REVIEW.json OPTIONS.json REQUEST.json RESPONSE.json IMPORTER [CLAIMED_MODEL]
  review-answer GROUP OPERATION QUESTIONS_RECEIPT REVIEW.json OPTIONS.json DECISION.json
  review-history
  resolve GROUP OPERATION SELECTED_HEAD HEAD HEAD [HEAD ...]
  snapshot SNAPSHOT_ID
  verify [--domain]";

#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error("{USAGE}")]
    Usage,
    #[error("this observation has no model request; use review --plan for its current status")]
    NoModelRequest,
    #[error("{path}: {source}")]
    Read { path: String, source: std::io::Error },
    #[error("{path}: {source}")]
    Json { path: String, source: serde_json::Error },
    #[error(transparent)]
    Output(#[from] serde_json::Error),
    #[error("stdout: {0}")]
    Write(#[source] io::Error),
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

impl Review {
    fn observation<'a>(&'a self, root: &'a Path) -> (ReviewObservation<'a>, &'a ReviewContext) {
        match self {
            Self::Synthetic { input, context } => (ReviewObservation::Synthetic(input), context),
            Self::Tex { tex, context } => (ReviewObservation::Tex { base: root, input: tex }, context),
            Self::Native { sources, context } => (ReviewObservation::Sources { base: root, input: sources }, context),
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "{error}");
            ExitCode::from(match &error {
                CliError::Usage | CliError::NoModelRequest | CliError::Json { .. } => 2,
                CliError::Read { .. } | CliError::Output(_) | CliError::Write(_) => 5,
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
        [cmd] if cmd == "--help" || cmd == "-h" => write_line(USAGE),
        [cmd, tex, yu, map, options @ ..] if cmd == "yumark-scan" || cmd == "yumark-diff" => {
            // The Tojihimo pair includes the source, cards and the
            // traversal index. Limit this reader separately from the store.
            const MAX_YUMARK_UNITS_BYTES: usize = 8 * MAX_RECORD_BYTES;
            let pair = match options {
                [] => None,
                [flag, path] if flag == "--units" => Some(load_bounded(path, MAX_YUMARK_UNITS_BYTES)?),
                _ => return Err(CliError::Usage),
            };
            // A read-only conversion map contains both manuscripts,
            // item text and the formula index. It is not a store record.
            const MAX_YUMARK_MAP_BYTES: usize = 4 * MAX_RECORD_BYTES;
            let map = load_bounded(map, MAX_YUMARK_MAP_BYTES)?;
            let tex = read_manuscript(tex)?;
            let yu = read_manuscript(yu)?;
            let mut report = if cmd == "yumark-scan" {
                yumark::scan(&tex, &yu, &map)?
            } else {
                yumark::diff(&tex, &yu, &map)?
            };
            if let Some(pair) = pair {
                report.attach_units(&pair)?;
            }
            output(&report)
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
        [cmd, group, mode, review, options] if cmd == "review" && matches!(mode.as_str(), "--plan" | "--emit-request") => {
            let review: Review = load(review)?;
            let options: ReviewOptions = load(options)?;
            let (observation, context) = review.observation(root);
            let plan = domain.review(group, observation, context, &options).prepare()?;
            if mode == "--plan" {
                output(&plan)
            } else if let ReviewPlan::Request { request } = plan {
                write_line(&serde_json::to_string(&request)?)
            } else {
                Err(CliError::NoModelRequest)
            }
        }
        [cmd, group, mode, operation, review, options, request, response, importer, claim @ ..]
            if cmd == "review" && mode == "--apply-response" && claim.len() <= 1 =>
        {
            let review: Review = load(review)?;
            let options: ReviewOptions = load(options)?;
            let request: ReviewRequestV1 = load_bounded(request, MAX_REQUEST_BYTES + 1)?;
            let response: ReviewResponseV1 = load_bounded(response, MAX_RESPONSE_BYTES)?;
            let (observation, context) = review.observation(root);
            output(&domain.review(group, observation, context, &options).import_response(
                operation, &request, &response, importer, claim.first().map(String::as_str),
            )?)
        }
        [cmd, group, operation, questions, review, options, decision] if cmd == "review-answer" => {
            let review: Review = load(review)?;
            let options: ReviewOptions = load(options)?;
            let decision: AuthorDecision = load_bounded(decision, MAX_RESPONSE_BYTES)?;
            let (observation, context) = review.observation(root);
            output(&domain.review(group, observation, context, &options).answer(
                operation, questions.parse()?, &decision,
            )?)
        }
        [cmd] if cmd == "review-history" => output(&domain.review_history()?),
        [cmd, group, operation, selected, expected @ ..] if cmd == "resolve" && expected.len() >= 2 => {
            output(&domain.resolve(group, operation, &heads(expected)?, selected.parse()?)?)
        }
        [cmd, artifact, operation, map, patch, expected @ ..] if cmd == "import-tojihimo-v3" => {
            let source = V3State {
                map: load_bounded(map, MAX_RECORD_BYTES)?,
                patch: load_bounded(patch, MAX_RECORD_BYTES)?,
            };
            output(&migration::import_v3(&store, artifact, operation, &heads(expected)?, &source)?)
        }
        [cmd, receipt] if cmd == "read-tojihimo-v3" => {
            output(&migration::read_v3(&store, receipt.parse()?)?)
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

fn read_manuscript(path: &str) -> Result<String, CliError> {
    let mut text = String::new();
    fs::File::open(path).and_then(|file| file.take(MAX_RECORD_BYTES as u64 + 1).read_to_string(&mut text))
        .map_err(|source| CliError::Read { path: path.into(), source })?;
    if text.len() > MAX_RECORD_BYTES {
        return Err(Error::InvalidSchema(format!("{path}: manuscript exceeds {MAX_RECORD_BYTES} bytes")).into());
    }
    Ok(text)
}

fn load<T: DeserializeOwned>(path: &str) -> Result<T, CliError> {
    let bytes = fs::read(path).map_err(|source| CliError::Read { path: path.into(), source })?;
    serde_json::from_slice(&bytes).map_err(|source| CliError::Json { path: path.into(), source })
}

fn load_bounded<T: DeserializeOwned>(path: &str, limit: usize) -> Result<T, CliError> {
    let mut bytes = Vec::new();
    fs::File::open(path).and_then(|file| file.take(limit as u64 + 1).read_to_end(&mut bytes))
        .map_err(|source| CliError::Read { path: path.into(), source })?;
    if bytes.len() > limit {
        return Err(Error::InvalidSchema(format!("{path}: JSON exceeds the {limit}-byte limit")).into());
    }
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
    write_line(&serde_json::to_string_pretty(value)?)
}

fn write_line(text: &str) -> Result<(), CliError> {
    writeln!(io::stdout().lock(), "{text}").map_err(CliError::Write)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_input_counts_utf8_and_crlf_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("日本語.json");
        let json = "\"λ😀\"\r\n";
        fs::write(&path, json).unwrap();
        let path = path.to_str().unwrap();

        assert_eq!(load_bounded::<String>(path, json.len()).unwrap(), "λ😀");
        assert!(matches!(
            load_bounded::<String>(path, json.len() - 1),
            Err(CliError::Store(Error::InvalidSchema(_)))
        ));
    }
}
