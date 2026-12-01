use std::{cell::Cell, collections::BTreeSet, fs, path::Path, process::{Command, Output}};

use kyogo::{Blob, Body, BodyKind, Error, Event, EventKind, ObjectId, Store};
use kyogo::correspondence::{
    ConfirmationOrigin, Correspondence, Evidence, GroupRevision, ProofCheck, ReviewContext,
    ReviewObservation, SyntheticInput, SyntheticObservation,
    review::*,
};
use serde::Deserialize;

#[derive(Clone, Deserialize)]
struct FixtureInput {
    input: SyntheticInput,
    context: ReviewContext,
}

struct Fixture {
    repo: tempfile::TempDir,
    group: GroupRevision,
    observation: FixtureInput,
    options: ReviewOptions,
}

impl Fixture {
    fn new() -> Self {
        let observation: FixtureInput = serde_json::from_str(include_str!("fixtures/k02/review.json")).unwrap();
        let options = ReviewOptions {
            task_policy: TaskPolicy {
                ruleset: observation.context.ruleset.clone(),
                prompt_revision: "synthetic-1".into(),
                comparison_language: "ja".into(),
            },
            permitted_renames: Vec::new(),
        };
        Self {
            repo: tempfile::tempdir().unwrap(),
            group: serde_json::from_str(include_str!("fixtures/k02/group.json")).unwrap(),
            observation, options,
        }
    }

    fn start(&self, domain: &Correspondence<'_>) -> ObjectId {
        domain.revise("register", &BTreeSet::new(), &self.group).unwrap()
    }

    fn session<'a>(&'a self, domain: &'a Correspondence<'a>) -> ReviewSession<'a> {
        domain.review("bounds", ReviewObservation::Synthetic(&self.observation.input),
            &self.observation.context, &self.options)
    }
}

fn request(session: &ReviewSession<'_>) -> ReviewRequestV1 {
    let ReviewPlan::Request { request } = session.prepare().unwrap() else { panic!("expected a request") };
    *request
}

struct Fake<F> {
    calls: Cell<usize>,
    respond: F,
}

impl<F> Fake<F> {
    fn new(respond: F) -> Self {
        Self { calls: Cell::new(0), respond }
    }
}

impl<F> ReviewModel for Fake<F>
where
    F: Fn(&ReviewRequestV1) -> std::result::Result<Vec<u8>, ModelFailure>,
{
    fn provider(&self) -> &str { "synthetic-provider" }
    fn model(&self) -> &str { "synthetic-model" }

    fn check(&self, request: &ReviewRequestV1) -> std::result::Result<Vec<u8>, ModelFailure> {
        self.calls.set(self.calls.get() + 1);
        (self.respond)(request)
    }
}

fn response(request: &ReviewRequestV1, verdicts: &[Verdict]) -> ReviewResponseV1 {
    assert_eq!(verdicts.len(), request.obligations.len());
    let choices = [
        (AuthorAction::ConfirmCorrespondence, "These claims correspond."),
        (AuthorAction::ChangeSource, "Revise the synthetic statement."),
        (AuthorAction::ChangeTable, "Revise the synthetic glossary."),
        (AuthorAction::ChangeStructure, "Split the synthetic group."),
    ];
    let obligations = request.obligations.iter().zip(verdicts).map(|((id, obligation), &verdict)| {
        (id.clone(), ObligationResult {
            verdict, covered_members: obligation.members.clone(),
            evidence: vec![Citation { excerpt: obligation.excerpts.first().unwrap().clone(), relative_byte_range: None }],
            reason_code: "synthetic-comparison".into(), rationale: "Fixed synthetic verdict.".into(),
            question: (verdict != Verdict::Match).then(|| Query {
                prompt: "Which treatment of the synthetic bound is intended?".into(),
                choices: choices.iter().map(|(action, label)| Choice { action: *action, label: (*label).into() }).collect(),
            }),
        })
    }).collect();
    ReviewResponseV1 {
        schema: RESPONSE_SCHEMA.into(), request_id: request.request_id, basis_digest: request.basis_digest,
        payload_digest: request.payload_digest, verdict: *verdicts.iter().max().unwrap(), obligations,
    }
}

fn fake_match(request: &ReviewRequestV1) -> std::result::Result<Vec<u8>, ModelFailure> {
    Ok(serde_json::to_vec(&response(request, &[Verdict::Match; 3])).unwrap())
}

fn outstanding(session: &ReviewSession<'_>) -> (ObjectId, Vec<AuthorQuestionV1>) {
    let request = request(session);
    let response = response(&request, &[Verdict::Match, Verdict::Mismatch, Verdict::Uncertain]);
    let ReviewApplication::Questions { receipt, questions } =
        session.import_response("compare", &request, &response, "synthetic-importer", Some("unverified claim")).unwrap()
    else { panic!("expected questions") };
    assert_eq!(session.import_response("compare", &request, &response, "synthetic-importer", Some("unverified claim")).unwrap(),
        ReviewApplication::Questions { receipt, questions: questions.clone() });
    assert_eq!(session.import_response("retry-import", &request, &response, "synthetic-importer", Some("unverified claim")).unwrap(),
        ReviewApplication::Questions { receipt, questions: questions.clone() });
    (receipt, questions)
}

fn answer(question: &AuthorQuestionV1, action: AuthorAction) -> AuthorAnswerV1 {
    AuthorAnswerV1 {
        schema: ANSWER_SCHEMA.into(), question_id: question.question_id, request_id: question.request_id,
        basis_digest: question.basis_digest, chosen_action: action, rationale: "Synthetic author decision.".into(),
    }
}

#[test]
fn matching_fake_model_is_versioned_replayable_and_independent_of_proof() {
    let mut fixture = Fixture::new();
    let upper = fixture.observation.input.artifacts.get_mut("proofs").unwrap().observations.get_mut("upper").unwrap();
    let SyntheticObservation::Found(upper) = upper else { panic!("missing synthetic proof") };
    upper.proof_check = Some(ProofCheck::Failed);
    let store = Store::new(fixture.repo.path());
    let domain = Correspondence::new(&store);
    fixture.start(&domain);
    let session = fixture.session(&domain);
    let request = request(&session);
    assert_eq!(request.schema, REQUEST_SCHEMA);
    assert_eq!(request.reason, ReviewReason::FirstReview);
    assert_eq!(request.sides["formal"].members.len(), 2);
    let lower = &request.sides["formal"].members["lower"].current;
    assert!(lower.normalized_type.is_some());
    assert!(lower.dependencies.iter().any(|id| request.excerpts[id].text == "bound premise"));
    assert_eq!(request.obligations.len(), 3);
    assert!(request.obligations.values().all(|obligation| obligation.members.len() >= 2));

    let fake = Fake::new(fake_match);
    let result = session.run_model("match", &fake).unwrap();
    let ModelRun::Applied { application: ReviewApplication::Confirmed { receipt } } = result
    else { panic!("expected a confirmed result") };
    let reopened_store = Store::new(fixture.repo.path());
    let reopened = Correspondence::new(&reopened_store);
    assert_eq!(fixture.session(&reopened).run_model("match", &fake).unwrap(), result);
    assert_eq!(fake.calls.get(), 1);
    assert_eq!(reopened_store.verify().unwrap().events().len(), 2);
    assert!(reopened.review_history().unwrap().is_empty());

    let stored = reopened.replay().unwrap()[&receipt].confirmation.clone().unwrap();
    assert_eq!(stored.evidence.origin(), ConfirmationOrigin::Model);
    assert_eq!(stored.evidence.actor, "synthetic-provider/synthetic-model");
    assert!(stored.mechanical.is_none());
    let Some(ReviewEvidence::Model { summary }) = stored.review else { panic!("expected model provenance") };
    assert_eq!(summary.payload_digest, request.payload_digest);
    assert_eq!(summary.basis_digest, request.basis_digest);
    assert_eq!(summary.attribution, ModelAttribution::Adapter {
        provider: "synthetic-provider".into(), model: "synthetic-model".into(),
    });
    let (snapshot, _) = reopened.snapshot(stored.members["upper"]).unwrap();
    assert_eq!(snapshot.proof_check, Some(ProofCheck::Failed));
    assert_eq!(fixture.session(&reopened).prepare().unwrap(), ReviewPlan::AlreadyConfirmed);
    assert_eq!(fixture.session(&reopened).run_model("skip", &fake).unwrap(),
        ModelRun::Plan { plan: ReviewPlan::AlreadyConfirmed });
    assert_eq!(fake.calls.get(), 1);
}

#[test]
fn invalid_wires_and_evidence_leave_the_store_untouched() {
    let fixture = Fixture::new();
    let store = Store::new(fixture.repo.path());
    let domain = Correspondence::new(&store);
    let head = fixture.start(&domain);
    let session = fixture.session(&domain);
    let request = request(&session);
    let valid = response(&request, &[Verdict::Match; 3]);
    let try_response = |altered: &ReviewResponseV1| {
        assert!(session.import_response("review", &request, altered, "fixture", None).is_err());
        assert_eq!(store.verify().unwrap().events().len(), 1);
    };
    let mut altered = valid.clone();
    altered.schema = "kyogo.review.response.v2".into();
    try_response(&altered);
    let mut altered = valid.clone();
    altered.payload_digest = head;
    try_response(&altered);
    let mut altered = valid.clone();
    altered.basis_digest = head;
    try_response(&altered);
    let mut altered = valid.clone();
    altered.request_id = head;
    try_response(&altered);
    let mut altered = valid.clone();
    altered.obligations.remove("compare-1");
    try_response(&altered);
    let mut altered = valid.clone();
    altered.obligations.insert("unexpected".into(), altered.obligations["compare-1"].clone());
    try_response(&altered);
    let mut altered = valid.clone();
    altered.obligations.get_mut("compare-1").unwrap().covered_members.insert("invented".into());
    try_response(&altered);
    let mut altered = valid.clone();
    altered.obligations.get_mut("compare-1").unwrap().evidence[0].excerpt = "invented".into();
    try_response(&altered);
    let mut altered = valid.clone();
    altered.obligations.get_mut("compare-1").unwrap().evidence[0].excerpt =
        request.sides["ja"].members["ja"].current.statement[0].clone();
    try_response(&altered);
    let mut altered = valid.clone();
    altered.obligations.get_mut("compare-2").unwrap().evidence[0] = Citation {
        excerpt: request.sides["ja"].members["ja"].current.statement[0].clone(),
        relative_byte_range: Some((1, 3)),
    };
    try_response(&altered);
    let mut altered = valid.clone();
    altered.verdict = Verdict::Uncertain;
    try_response(&altered);
    let mut altered = response(&request, &[Verdict::Match, Verdict::Mismatch, Verdict::Uncertain]);
    altered.obligations.get_mut("compare-2").unwrap().question = None;
    try_response(&altered);
    let mut altered = valid.clone();
    altered.obligations.get_mut("compare-1").unwrap().rationale = "x".repeat(4097);
    try_response(&altered);
    let mut altered_request = request.clone();
    altered_request.excerpts.values_mut().next().unwrap().text.push('x');
    assert!(session.import_response("review", &altered_request, &valid, "fixture", None).is_err());

    let duplicate_map = serde_json::to_string(&valid).unwrap().replace(
        "\"compare-1\":", &format!("\"compare-1\":{},\"compare-1\":", serde_json::to_string(&valid.obligations["compare-1"]).unwrap()),
    );
    assert!(ReviewResponseV1::from_json(duplicate_map.as_bytes()).is_err());
    let mut value = serde_json::to_value(&valid).unwrap();
    value["obligations"]["compare-1"]["covered_members"] = serde_json::json!(["en", "en", "lower", "upper"]);
    assert!(ReviewResponseV1::from_json(&serde_json::to_vec(&value).unwrap()).is_err());
    let mut value = serde_json::to_value(&valid).unwrap();
    value["provider"] = serde_json::json!("forged");
    assert!(ReviewResponseV1::from_json(&serde_json::to_vec(&value).unwrap()).is_err());
    assert!(ReviewResponseV1::from_json(&vec![b' '; MAX_RESPONSE_BYTES + 1]).is_err());

    let spoof = Evidence { method: "model".into(), actor: "forged".into(), note: "forged".into() };
    assert!(domain.confirm("bounds", "spoof", &request.basis, &fixture.observation.input, &fixture.observation.context, &spoof).is_err());
    let result = session.import_response("review", &request, &valid, "fixture", Some("claimed-model")).unwrap();
    assert_eq!(session.import_response("review", &request, &valid, "fixture", Some("claimed-model")).unwrap(), result);
    assert!(matches!(session.import_response("review", &request, &valid, "other-importer", None),
        Err(Error::OperationReuse(_))));
    assert!(matches!(session.import_response("register", &request, &valid, "fixture", Some("claimed-model")), Err(Error::OperationReuse(_))));
    assert_eq!(store.verify().unwrap().events().len(), 2);
    let ReviewApplication::Confirmed { receipt } = result else { panic!("expected import confirmation") };
    let review = domain.replay().unwrap()[&receipt].confirmation.as_ref().unwrap().review.clone();
    assert!(matches!(review, Some(ReviewEvidence::Model { summary }) if summary.attribution ==
        ModelAttribution::Imported { importer: "fixture".into(), claimed_model: Some("claimed-model".into()) }));
}

#[test]
fn only_outstanding_obligations_become_questions_and_author_confirmation_is_human() {
    let fixture = Fixture::new();
    let store = Store::new(fixture.repo.path());
    let domain = Correspondence::new(&store);
    let head = fixture.start(&domain);
    let session = fixture.session(&domain);
    let (receipt, questions) = outstanding(&session);
    assert_eq!(questions.iter().map(|question| question.verdict).collect::<Vec<_>>(),
        [Verdict::Mismatch, Verdict::Uncertain]);
    assert!(questions.iter().all(|question| question.evidence.iter().all(|quote|
        quote.source.end - quote.source.start == quote.text.len() as u64)));
    assert_eq!(domain.heads("bounds").unwrap(), [head].into());
    assert_eq!(session.prepare().unwrap(), ReviewPlan::AwaitingAuthor { receipt, questions: questions.clone() });
    let fake = Fake::new(fake_match);
    assert!(matches!(session.run_model("retry-pending", &fake).unwrap(),
        ModelRun::Plan { plan: ReviewPlan::AwaitingAuthor { .. } }));
    assert_eq!(fake.calls.get(), 0);

    let mut decision = AuthorDecision {
        author: "synthetic-author".into(),
        answers: questions.iter().rev().map(|question| answer(question, AuthorAction::ConfirmCorrespondence)).collect(),
    };
    let mut partial = decision.clone();
    partial.answers.pop();
    assert!(session.answer("answer", receipt, &partial).is_err());
    let mut duplicate = decision.clone();
    duplicate.answers[0] = duplicate.answers[1].clone();
    assert!(session.answer("answer", receipt, &duplicate).is_err());
    let mut stale = decision.clone();
    stale.answers[0].basis_digest = head;
    assert!(matches!(session.answer("answer", receipt, &stale), Err(Error::StaleBasis(_))));
    assert_eq!(store.verify().unwrap().events().len(), 2);

    let result = session.answer("answer", receipt, &decision).unwrap();
    decision.answers.reverse();
    let reopened = Correspondence::new(&store);
    assert_eq!(fixture.session(&reopened).answer("answer", receipt, &decision).unwrap(), result);
    let mut conflict = decision.clone();
    conflict.author = "different-author".into();
    assert!(matches!(fixture.session(&reopened).answer("answer", receipt, &conflict), Err(Error::OperationReuse(_))));
    let ReviewApplication::Confirmed { receipt: confirmation } = result else { panic!("expected human confirmation") };
    let replay = reopened.replay().unwrap();
    let stored = replay[&confirmation].confirmation.as_ref().unwrap();
    assert_eq!(stored.evidence.origin(), ConfirmationOrigin::Human);
    assert_eq!(stored.evidence.actor, "synthetic-author");
    assert!(matches!(&stored.review, Some(ReviewEvidence::Author { questions, .. }) if *questions == receipt));
    assert_eq!(store.verify().unwrap().events().len(), 3);
}

#[test]
fn timeout_unavailable_invalid_json_and_retry_do_not_publish_unsuccessful_attempts() {
    let fixture = Fixture::new();
    let store = Store::new(fixture.repo.path());
    let domain = Correspondence::new(&store);
    fixture.start(&domain);
    let session = fixture.session(&domain);
    let step = Cell::new(0);
    let fake = Fake::new(|request: &ReviewRequestV1| match step.replace(step.get() + 1) {
        0 => Err(ModelFailure::Timeout),
        1 => Err(ModelFailure::Unavailable("synthetic transport".into())),
        2 => Ok(b"{".to_vec()),
        _ => fake_match(request),
    });
    assert!(matches!(session.run_model("retry", &fake), Err(ModelRunError::Runtime(ModelFailure::Timeout))));
    assert!(matches!(session.run_model("retry", &fake), Err(ModelRunError::Runtime(ModelFailure::Unavailable(_)))));
    assert!(matches!(session.run_model("retry", &fake), Err(ModelRunError::Review(Error::InvalidSchema(_)))));
    assert_eq!(store.verify().unwrap().events().len(), 1);
    let finished = session.run_model("retry", &fake).unwrap();
    assert_eq!(session.run_model("retry", &fake).unwrap(), finished);
    assert_eq!(fake.calls.get(), 4);
}

#[test]
fn response_is_rejected_when_the_group_advances_during_model_execution() {
    let fixture = Fixture::new();
    let store = Store::new(fixture.repo.path());
    let domain = Correspondence::new(&store);
    let head = fixture.start(&domain);
    let session = fixture.session(&domain);
    let fake = Fake::new(|request: &ReviewRequestV1| {
        domain.revise("concurrent-edit", &[head].into(), &fixture.group).unwrap();
        fake_match(request)
    });
    assert!(matches!(session.run_model("stale", &fake), Err(ModelRunError::Review(Error::StaleBasis(_)))));
    assert_eq!(fake.calls.get(), 1);
    assert_eq!(store.verify().unwrap().events().len(), 2);
    assert!(domain.review_history().unwrap().is_empty());
}

#[test]
fn pending_adapter_response_replays_and_unsubmitted_answer_expires_on_source_change() {
    let mut fixture = Fixture::new();
    let store = Store::new(fixture.repo.path());
    let domain = Correspondence::new(&store);
    fixture.start(&domain);
    let fake = Fake::new(|wire: &ReviewRequestV1| {
        let mut response = response(wire, &[Verdict::Match, Verdict::Mismatch, Verdict::Match]);
        response.obligations.get_mut("compare-2").unwrap().evidence[0] = Citation {
            excerpt: wire.sides["ja"].members["ja"].current.statement[0].clone(),
            relative_byte_range: Some((0, 6)),
        };
        Ok(serde_json::to_vec(&response).unwrap())
    });
    let result = fixture.session(&domain).run_model("pending", &fake).unwrap();
    let ModelRun::Applied { application: ReviewApplication::Questions { receipt, questions } } = &result else {
        panic!("expected a question")
    };
    assert_eq!(questions[0].evidence[0].text, "すべ");
    assert_eq!(questions[0].evidence[0].source.start, 14);
    assert_eq!(questions[0].evidence[0].source.end, 20);
    let reopened = Correspondence::new(&store);
    assert_eq!(fixture.session(&reopened).run_model("pending", &fake).unwrap(), result);
    assert_eq!(fake.calls.get(), 1);

    let decision = AuthorDecision {
        author: "synthetic-author".into(),
        answers: vec![answer(&questions[0], AuthorAction::ConfirmCorrespondence)],
    };
    fixture.observation.input.artifacts.get_mut("paper-en").unwrap().files
        .insert("synthetic.txt".into(), "A modified source basis.".into());
    assert!(matches!(fixture.session(&reopened).answer("late", *receipt, &decision), Err(Error::StaleBasis(_))));
    assert!(matches!(fixture.session(&reopened).run_model("pending", &fake),
        Err(ModelRunError::Review(Error::StaleBasis(_)))));
    assert_eq!(fake.calls.get(), 1);
    assert_eq!(store.verify().unwrap().events().len(), 2);
}

fn write_glossary(store: &Store, prior: Option<ObjectId>, operation: &str, concept: &str) -> (ObjectId, ObjectId) {
    let glossary = GlossaryV1 {
        entries: [
            ScopedGlossaryEntry { side: "ja".into(), scope: "claim".into(), concept: concept.into(), spelling: "上界".into() },
            ScopedGlossaryEntry { side: "ja".into(), scope: "unrelated".into(), concept: "unrelated".into(), spelling: "上界".into() },
        ].into(),
    };
    let json = serde_json::to_string(&serde_json::to_value(glossary).unwrap()).unwrap();
    let payload = store.put_blob(&Blob(json)).unwrap();
    let body = Body {
        kind: BodyKind::Glossary,
        fields: [("schema".into(), "1".into()), ("payload".into(), payload.to_string())].into(),
        blobs: [payload].into(),
    };
    let id = store.put_body(&body).unwrap();
    let head = store.commit(&Event {
        kind: EventKind::Update, operation_id: operation.into(),
        target: "tables/synthetic".into(), parents: prior.into_iter().collect(), bodies: [id].into(),
    }, &[body]).unwrap();
    (head, id)
}

#[test]
fn structure_table_and_source_answers_each_close_the_old_basis_and_start_a_new_request() {
    for action in [AuthorAction::ChangeStructure, AuthorAction::ChangeTable, AuthorAction::ChangeSource] {
        let mut fixture = Fixture::new();
        let store = Store::new(fixture.repo.path());
        let domain = Correspondence::new(&store);
        let head = fixture.start(&domain);
        let (old_table, old_glossary) = write_glossary(&store, None, "table", "old-concept");
        fixture.observation.context.glossary_revision = Some(old_glossary);
        fixture.observation.context.shared_heads.insert("tables/synthetic".into(), [old_table].into());
        let session = fixture.session(&domain);
        let old_request = request(&session);
        assert_eq!(old_request.glossary.len(), 1);
        assert_eq!(old_request.glossary[0].concept, "old-concept");
        let (receipt, questions) = outstanding(&session);
        let decision = AuthorDecision {
            author: "synthetic-author".into(), answers: vec![answer(&questions[0], action)],
        };
        let applied = session.answer("change", receipt, &decision).unwrap();
        let ReviewApplication::Reobserve { receipt: restart, changes } = &applied else {
            panic!("expected to restart observation")
        };
        assert_eq!(*changes, [action].into());
        let reopened = Correspondence::new(&store);
        assert_eq!(fixture.session(&reopened).answer("change", receipt, &decision).unwrap(), applied);
        assert_eq!(fixture.session(&reopened).prepare().unwrap(), ReviewPlan::Blocked { reason: ReviewBlock::Reobserve });
        assert!(matches!(&reopened.review_history().unwrap()[restart],
            ReviewJournalEntry::Restart { decision: stored, .. } if stored == &decision));

        match action {
            AuthorAction::ChangeStructure => {
                fixture.group.sides.get_mut("formal").unwrap().members.remove("upper");
                domain.revise("new-members", &[head].into(), &fixture.group).unwrap();
            }
            AuthorAction::ChangeTable => {
                let (new_table, new_glossary) = write_glossary(&store, Some(old_table), "new-table", "new-concept");
                assert!(matches!(fixture.session(&domain).answer("change", receipt, &decision), Err(Error::StaleBasis(_))));
                fixture.observation.context.glossary_revision = Some(new_glossary);
                fixture.observation.context.shared_heads.insert("tables/synthetic".into(), [new_table].into());
            }
            AuthorAction::ChangeSource => {
                fixture.observation.input.artifacts.get_mut("paper-ja").unwrap().files
                    .insert("main.txt".into(), "Synthetic source revision".into());
            }
            AuthorAction::ConfirmCorrespondence => unreachable!(),
        }
        let current = fixture.session(&domain);
        assert!(matches!(current.answer("change", receipt, &decision), Err(Error::StaleBasis(_))));
        let stale = response(&old_request, &[Verdict::Match; 3]);
        assert!(matches!(current.import_response("again", &old_request, &stale, "fixture", None), Err(Error::StaleBasis(_))));
        let new_request = request(&current);
        assert_ne!(old_request.basis_digest, new_request.basis_digest);
        assert_ne!(old_request.request_id, new_request.request_id);
        assert!(domain.replay().unwrap().values().all(|head| head.confirmation.is_none()));
    }
}

#[test]
fn membership_diff_uses_previous_confirmation_and_keeps_removed_ids_local() {
    let mut fixture = Fixture::new();
    let store = Store::new(fixture.repo.path());
    let domain = Correspondence::new(&store);
    fixture.start(&domain);
    let fake = Fake::new(fake_match);
    let ModelRun::Applied { application: ReviewApplication::Confirmed { receipt } } =
        fixture.session(&domain).run_model("prior", &fake).unwrap()
    else { panic!("expected prior") };
    fixture.group.sides.get_mut("formal").unwrap().members.remove("upper");
    domain.revise("edit", &[receipt].into(), &fixture.group).unwrap();
    let session = fixture.session(&domain);
    let wire = request(&session);
    assert_eq!(wire.reason, ReviewReason::MembershipChange);
    assert_eq!(wire.diffs["upper"].kind, DiffKind::Removed);
    assert!(wire.removed_members.contains_key("upper"));
    assert!(wire.diffs["upper"].old.iter().all(|id| wire.excerpts.contains_key(id)));
    assert!(wire.sides["formal"].members["lower"].previous.is_some());
    let fake = Fake::new(|wire: &ReviewRequestV1| {
        let mut response = response(wire, &[Verdict::Match; 3]);
        let result = response.obligations.get_mut("compare-1").unwrap();
        result.evidence[0].excerpt = wire.removed_members["upper"].previous.statement[0].clone();
        Ok(serde_json::to_vec(&response).unwrap())
    });
    assert!(matches!(session.run_model("new-confirmation", &fake).unwrap(),
        ModelRun::Applied { application: ReviewApplication::Confirmed { .. } }));
    assert_eq!(domain.replay().unwrap().len(), 4);
}

#[test]
fn incomplete_and_over_budget_observations_do_not_call_the_model() {
    let mut fixture = Fixture::new();
    let store = Store::new(fixture.repo.path());
    let domain = Correspondence::new(&store);
    fixture.start(&domain);
    let fake = Fake::new(fake_match);
    let artifact = fixture.observation.input.artifacts.get_mut("paper-en").unwrap();
    let original = artifact.clone();
    artifact.observations.insert("bounds".into(), SyntheticObservation::Missing);
    assert!(matches!(fixture.session(&domain).run_model("missing", &fake),
        Err(ModelRunError::Review(Error::IncompleteObservation { .. }))));
    let artifact = fixture.observation.input.artifacts.get_mut("paper-en").unwrap();
    *artifact = original;
    let large = "x".repeat(MAX_REQUEST_BYTES + 1);
    artifact.files.insert("translation/statement.txt".into(), large.clone());
    let SyntheticObservation::Found(statement) = artifact.observations.get_mut("bounds").unwrap() else { panic!() };
    statement.start = 0;
    statement.end = large.len() as u64;
    assert_eq!(fixture.session(&domain).run_model("large", &fake).unwrap(),
        ModelRun::Plan { plan: ReviewPlan::Blocked { reason: ReviewBlock::InputBudget } });
    assert_eq!(fake.calls.get(), 0);
    assert_eq!(store.verify().unwrap().events().len(), 1);
}

fn cli(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kyogo")).arg("--root").arg(root)
        .args(args).output().unwrap()
}

#[test]
fn offline_cli_outputs_the_library_request_and_round_trips_a_fake_response() {
    let fixture = Fixture::new();
    let root = fixture.repo.path();
    let store = Store::new(root);
    let domain = Correspondence::new(&store);
    fixture.start(&domain);
    let expected = request(&fixture.session(&domain));
    let review = root.join("review.json");
    let options = root.join("options.json");
    let request = root.join("request.json");
    let response_path = root.join("response.json");
    fs::write(&review, include_bytes!("fixtures/k02/review.json")).unwrap();
    fs::write(&options, serde_json::to_vec(&fixture.options).unwrap()).unwrap();
    let output = cli(root, &["review", "bounds", "--emit-request", review.to_str().unwrap(), options.to_str().unwrap()]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(serde_json::from_slice::<ReviewRequestV1>(&output.stdout).unwrap(), expected);
    fs::write(&request, output.stdout).unwrap();
    fs::write(&response_path, fake_match(&expected).unwrap()).unwrap();
    let args = [
        "review", "bounds", "--apply-response", "import", review.to_str().unwrap(), options.to_str().unwrap(),
        request.to_str().unwrap(), response_path.to_str().unwrap(), "synthetic-importer", "fake-model",
    ];
    let result = cli(root, &args);
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(cli(root, &args).stdout, result.stdout);
    assert!(matches!(serde_json::from_slice::<ReviewApplication>(&result.stdout).unwrap(), ReviewApplication::Confirmed { .. }));
    assert!(cli(root, &["verify", "--domain"]).status.success());
}

#[test]
fn saved_questions_require_the_original_prompt_revision() {
    let mut fixture = Fixture::new();
    let store = Store::new(fixture.repo.path());
    let domain = Correspondence::new(&store);
    let initial = fixture.start(&domain);
    let (receipt, questions) = outstanding(&fixture.session(&domain));
    let decision = AuthorDecision {
        author: "synthetic-author".into(),
        answers: questions.iter().map(|question| answer(question, AuthorAction::ConfirmCorrespondence)).collect(),
    };
    let original_revision = fixture.options.task_policy.prompt_revision.clone();
    fixture.options.task_policy.prompt_revision = "synthetic-2".into();
    let session = fixture.session(&domain);
    assert!(matches!(session.prepare(), Err(Error::StaleBasis(_))));
    assert!(matches!(session.answer("revised-prompt", receipt, &decision), Err(Error::StaleBasis(_))));
    assert_eq!(domain.heads("bounds").unwrap(), [initial].into());

    fixture.options.task_policy.prompt_revision = original_revision;
    assert_eq!(fixture.session(&domain).prepare().unwrap(), ReviewPlan::AwaitingAuthor { receipt, questions });
    assert!(matches!(
        fixture.session(&domain).answer("revised-prompt", receipt, &decision).unwrap(),
        ReviewApplication::Confirmed { .. }
    ));
}
