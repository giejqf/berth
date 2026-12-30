//! Fleets (ADR 0043): questions and findings of managed slots go to the
//! stack owner, who answers or raises them; the user decides later.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use berth_core::{
    AnswerDelivery, AskAnswer, Effect, Engine, FleetMember, FleetRole, MemberStatus, Slot,
    SlotState, Store, WorkflowState,
    ids::{new_id, now_ms},
    messages::Delivery,
};
use berth_protocol::{
    AnswerSlotInput, AnsweredBy, FindingAction, FindingDecision, FindingInput, FindingLevel, Fleet,
    FleetItem, FleetReportKind, NodeOutcome, NodePayload, NodeQuestion, NodeReply, NodeReview,
    NodeSummary, Origin, OriginKind, Outcome, OutcomeKind, Reply, RoundEnded, Routed, RoutedStatus,
    SidecarToApp, Summary, TerminalKind,
};

struct World {
    store: Store,
    engine: Engine,
    owner: String,
    /// The managed slot's workflow.
    wf: String,
}

fn slot(store: &Store, repo_id: &str, name: &str) -> Slot {
    let mut slot = Slot {
        id: new_id(),
        repo_id: repo_id.to_owned(),
        slot_type: "worktree".into(),
        name: name.into(),
        custom_name: None,
        model: None,
        effort: None,
        codex_model: None,
        codex_effort: None,
        state: SlotState::Ready,
        state_detail: None,
        checkout_path: Some(format!("/tmp/{name}")),
        placement: "host".into(),
        branch: format!("berth/{name}"),
        base_ref: "main".into(),
        created_at: now_ms(),
        number: 0,
    };
    store.insert_slot(&mut slot).unwrap();
    slot
}

fn origin(title: &str) -> Origin {
    Origin {
        kind: OriginKind::Thought,
        r#ref: String::new(),
        title: title.into(),
        body: String::new(),
        custom_prompt: None,
        url: None,
    }
}

impl World {
    /// Slot 1 is a stack owner, idle after its first round; slot 2, which it
    /// manages, works in its first.
    fn new() -> Self {
        let store = Store::open_in_memory().unwrap();
        let repo = store.upsert_repo(Path::new("/tmp/repo")).unwrap();
        let (a, b) = (
            slot(&store, &repo.id, "checkout"),
            slot(&store, &repo.id, "api"),
        );
        store.set_fleet_role(&a.id, &FleetRole::Owner).unwrap();
        store
            .set_fleet_role(&b.id, &FleetRole::Managed(a.id.clone()))
            .unwrap();
        let owner = Engine::create_workflow(&store, &a.id, origin("Checkout"))
            .unwrap()
            .id;
        let wf = Engine::create_workflow(&store, &b.id, origin("Backend"))
            .unwrap()
            .id;
        let mut w = Self {
            store,
            engine: Engine::new(),
            owner,
            wf,
        };
        for id in [w.owner.clone(), w.wf.clone()] {
            w.engine.session_started(&id);
            w.engine.begin_origin_round(&w.store, &id).unwrap();
        }
        let owner = w.owner.clone();
        w.apply(&owner, &ended(TerminalKind::Reply));
        w
    }

    fn apply(&mut self, wf: &str, msg: &SidecarToApp) -> Vec<Effect> {
        self.engine.apply(&self.store, wf, msg).unwrap()
    }

    /// The managed slot asks, and the question reaches the stack owner.
    fn ask(&mut self, msg: &SidecarToApp) -> String {
        let wf = self.wf.clone();
        let fx = self.apply(&wf, msg);
        let ask_id = fx
            .iter()
            .find_map(|e| match e {
                Effect::AskOwner { ask_id, .. } => Some(ask_id.clone()),
                _ => None,
            })
            .expect("the stack owner is asked");
        let delivery = match self.state(&self.owner) {
            WorkflowState::Idle => Delivery::Wake,
            _ => Delivery::Join,
        };
        let (owner, (turn, _)) = self
            .engine
            .ask_owner(&self.store, &wf, &ask_id, &delivery)
            .unwrap()
            .expect("a turn");
        assert_eq!(owner, self.owner);
        turn
    }

    fn state(&self, wf: &str) -> WorkflowState {
        self.store.workflow(wf).unwrap().state
    }

    fn slot_of(&self, wf: &str) -> Slot {
        let id = self.store.workflow(wf).unwrap().slot_id;
        self.store.slot(&id).unwrap()
    }

    /// The latest question or review in the managed slot's flow, and its
    /// copy in the stack owner's.
    fn routed(&self) -> (Routed, Option<Routed>) {
        let own = self
            .store
            .nodes(&self.wf)
            .unwrap()
            .into_iter()
            .rev()
            .find_map(|n| match n.payload {
                NodePayload::Question(q) => q.routed,
                NodePayload::Review(r) => r.routed,
                _ => None,
            })
            .expect("a routed question");
        let copy = self.copies().pop().and_then(|f| f.routed().cloned());
        (own, copy)
    }

    fn copies(&self) -> Vec<Fleet> {
        self.store
            .fleet_nodes(&self.owner)
            .unwrap()
            .into_iter()
            .filter_map(|n| match n.payload {
                NodePayload::Fleet(f) => Some(f),
                _ => None,
            })
            .collect()
    }

    /// Both sides stand at `status`.
    #[track_caller]
    fn assert_stands(&self, status: RoutedStatus) -> Routed {
        let (own, copy) = self.routed();
        assert_eq!(own.status, status);
        assert_eq!(copy.as_ref(), Some(&own), "both flows say the same");
        own
    }

    fn answer(&mut self, input: &AnswerSlotInput) -> Result<AnswerDelivery, String> {
        let plan =
            Engine::check_slot_answer(&self.store, &self.slot_of(&self.wf), input).unwrap()?;
        Ok(self.engine.answer_slot(&self.store, &plan).unwrap().0)
    }
}

fn ended(kind: TerminalKind) -> SidecarToApp {
    SidecarToApp::RoundEnded(RoundEnded {
        terminal_kind: kind,
        cost_usd: 0.1,
        duration_ms: 1000,
        nudges: 0,
        last_text: None,
    })
}

fn question(id: &str) -> SidecarToApp {
    SidecarToApp::NodeQuestion(NodeQuestion {
        question_id: id.into(),
        question: "Which store?".into(),
        options: vec![
            "SQLite — nothing to run".into(),
            "Postgres — scales past one node".into(),
        ],
        allow_free_text: true,
    })
}

fn review(id: &str) -> SidecarToApp {
    let finding = |title: &str, suggested| FindingInput {
        level: FindingLevel::High,
        title: title.into(),
        detail: "why".into(),
        path: Some("src/a.rs".into()),
        line: Some(3),
        suggested,
    };
    SidecarToApp::NodeReview(NodeReview {
        review_id: id.into(),
        summary: Some("Two findings.".into()),
        findings: vec![
            finding("Unchecked unwrap", FindingAction::Fix),
            finding("Naming", FindingAction::Decide),
        ],
    })
}

fn text(answer: &str, raise: Option<&str>) -> AnswerSlotInput {
    AnswerSlotInput {
        slot: "2".into(),
        answer: Some(answer.into()),
        decisions: None,
        raise_to_user: raise.map(Into::into),
    }
}

fn decisions(list: Vec<(u32, FindingAction, Option<&str>)>) -> AnswerSlotInput {
    AnswerSlotInput {
        slot: "2".into(),
        answer: None,
        decisions: Some(
            list.into_iter()
                .map(|(finding, action, note)| FindingDecision {
                    finding,
                    action,
                    note: note.map(Into::into),
                })
                .collect(),
        ),
        raise_to_user: None,
    }
}

#[test]
fn a_managed_slots_question_goes_to_the_stack_owner_first() {
    let mut w = World::new();
    let turn = w.ask(&question("q1"));
    assert!(
        turn.starts_with("Slot 2 (\"Backend\", branch `berth/api`) asks you"),
        "{turn}"
    );
    assert!(
        turn.contains("1. SQLite — nothing to run\n2. Postgres"),
        "{turn}"
    );
    assert!(turn.contains("answer_slot (slot: \"2\")"), "{turn}");
    w.assert_stands(RoutedStatus::WithOwner);
    // It woke the stack owner, and the rail knows the user isn't waited for.
    assert_eq!(w.state(&w.owner), WorkflowState::Running);
    let facts = w.store.workflow_facts(&w.wf).unwrap();
    assert!(facts.with_owner && facts.question_at.is_some());
    assert!(!w.store.workflow_facts(&w.owner).unwrap().with_owner);

    // The option's number is the option.
    let d = w.answer(&text("2", None)).unwrap();
    assert_eq!(
        d,
        AnswerDelivery::Answer {
            question_id: "q1".into(),
            text: "Postgres — scales past one node".into(),
            by: AnsweredBy::Owner,
        }
    );
    w.assert_stands(RoutedStatus::Answered);
    assert_eq!(w.state(&w.wf), WorkflowState::Running);
    assert!(!w.store.workflow_facts(&w.wf).unwrap().with_owner);
    // Nothing waits any more.
    let again = w.answer(&text("SQLite", None)).unwrap_err();
    assert!(again.contains("waits for no answer"), "{again}");
}

#[test]
fn a_raised_question_goes_on_with_the_suggestion_until_the_user_decides() {
    let mut w = World::new();
    w.ask(&question("q1"));
    let d = w
        .answer(&text("sqlite", Some("It decides what we pay for hosting.")))
        .unwrap();
    assert_eq!(
        d,
        AnswerDelivery::Answer {
            question_id: "q1".into(),
            text: "SQLite — nothing to run".into(),
            by: AnsweredBy::Suggestion,
        }
    );
    // The slot goes on; both flows and the rail say there is a decision left.
    assert_eq!(w.state(&w.wf), WorkflowState::Running);
    let r = w.assert_stands(RoutedStatus::Raised);
    assert_eq!(
        r.why.as_deref(),
        Some("It decides what we pay for hosting.")
    );
    assert_eq!(w.store.workflow_facts(&w.wf).unwrap().raised, 1);
    assert_eq!(w.store.workflow_facts(&w.owner).unwrap().raised, 1);

    // The user decides otherwise while the slot works: it joins the round.
    let wf = w.wf.clone();
    let decided = Engine::decide_raised(
        &w.store,
        &wf,
        "q1",
        Some(&AskAnswer::Text("Postgres".into())),
    )
    .unwrap();
    let report = decided.report.expect("the stack owner is told");
    assert_eq!(report.kind, FleetReportKind::Decision);
    // The flow says what changed; the agent also reads what to do about it.
    assert_eq!(
        report.text,
        "Which store?\n\n- Suggested: SQLite — nothing to run\n\
         - Decided: Postgres — scales past one node"
    );
    let slot = w
        .store
        .slot(&w.store.workflow(&wf).unwrap().slot_id)
        .unwrap();
    let turn = berth_core::fleet::report_turn(&slot, "Backend", &report);
    assert!(
        turn.starts_with("The user decided what you raised for Slot 2 (\"Backend\""),
        "{turn}"
    );
    assert!(turn.contains(&report.text) && turn.contains("tell the other slots"));
    let r = w.assert_stands(RoutedStatus::Changed);
    assert_eq!(
        r.decision.as_deref(),
        Some("Postgres — scales past one node")
    );
    assert!(r.untold);
    let (turn, _) = w
        .engine
        .tell_decisions(&w.store, &wf, &Delivery::Join)
        .unwrap();
    let (turn, _) = turn.unwrap();
    assert!(turn.contains("You asked: \"Which store?\""), "{turn}");
    assert!(turn.contains("I decided otherwise: Postgres"), "{turn}");
    // Told once, as a message of the user's in the slot's flow.
    assert!(!w.assert_stands(RoutedStatus::Changed).untold);
    let (none, _) = w
        .engine
        .tell_decisions(&w.store, &wf, &Delivery::Join)
        .unwrap();
    assert!(none.is_none());
    let nodes = w.store.nodes(&wf).unwrap();
    assert!(
        matches!(&nodes.last().unwrap().payload, NodePayload::Prompt(p) if p.text == turn && p.decision)
    );
    // It settles the fleet's question: what the agent answers goes to the
    // stack owner, as without it.
    let fx = w.apply(
        &wf,
        &SidecarToApp::NodeReply(NodeReply {
            reply: Reply {
                message: "Moved it over.".into(),
            },
        }),
    );
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::ReportToOwner { report, .. } if report.kind == FleetReportKind::Reply))
    );
    assert!(!w.store.workflow_facts(&wf).unwrap().reply_to_user);
    // And only once decided.
    assert!(Engine::decide_raised(&w.store, &wf, "q1", None).is_err());
    assert_eq!(w.store.workflow_facts(&w.owner).unwrap().raised, 0);
}

#[test]
fn keeping_the_suggestion_tells_nobody() {
    let mut w = World::new();
    let wf = w.wf.clone();
    w.ask(&question("q1"));
    w.answer(&text("SQLite", Some("Cost."))).unwrap();
    // The suggestion again is keeping it, however it is written.
    let decided =
        Engine::decide_raised(&w.store, &wf, "q1", Some(&AskAnswer::Text("sqlite".into())))
            .unwrap();
    assert!(decided.report.is_none());
    let r = w.assert_stands(RoutedStatus::Kept);
    assert!(r.decided_at.is_some() && !r.untold && r.decision.is_none());
    let (none, _) = w
        .engine
        .tell_decisions(&w.store, &wf, &Delivery::Join)
        .unwrap();
    assert!(none.is_none());
}

#[test]
fn a_decision_that_cant_reach_the_agent_leads_its_next_turn() {
    let mut w = World::new();
    let wf = w.wf.clone();
    w.ask(&question("q1"));
    w.answer(&text("SQLite", Some("Cost."))).unwrap();
    w.apply(&wf, &ended(TerminalKind::WriteSummary));
    let otherwise = AskAnswer::Text("Use the shared cluster".into());
    Engine::decide_raised(&w.store, &wf, "q1", Some(&otherwise)).unwrap();
    let sub = w
        .engine
        .submit_prompt(&w.store, &wf, "Go on", vec![], false)
        .unwrap();
    assert!(
        sub.turn_text
            .contains("I decided otherwise: Use the shared cluster")
    );
    assert!(sub.turn_text.ends_with("\n\nGo on"), "{}", sub.turn_text);
    assert!(!w.assert_stands(RoutedStatus::Changed).untold);
}

#[test]
fn review_findings_go_to_the_stack_owner_and_back() {
    let mut w = World::new();
    let wf = w.wf.clone();
    let turn = w.ask(&review("r1"));
    assert!(turn.contains("presents code review findings"), "{turn}");
    assert!(
        turn.contains("2. [high] Naming (src/a.rs:3)\nwhy\nIts agent suggests: decide"),
        "{turn}"
    );

    // A question's answer is no decision, every finding needs one, and only
    // those there are.
    assert!(
        w.answer(&text("fix all", None))
            .unwrap_err()
            .contains("`decisions`")
    );
    let e = w
        .answer(&decisions(vec![(1, FindingAction::Dismiss, None)]))
        .unwrap_err();
    assert!(e.contains("finding 2 (\"Naming\")"), "{e}");
    let e = w
        .answer(&decisions(vec![(3, FindingAction::Fix, None)]))
        .unwrap_err();
    assert!(e.contains("no finding 3"), "{e}");
    w.assert_stands(RoutedStatus::WithOwner);

    // One it leaves out goes as the slot's agent suggests.
    let mut input = decisions(vec![(2, FindingAction::Decide, Some("call it `Cart`"))]);
    input.raise_to_user = Some("It is the public API's name.".into());
    let d = w.answer(&input).unwrap();
    let AnswerDelivery::Review { text, by, .. } = d else {
        panic!("{d:?}")
    };
    assert_eq!(by, AnsweredBy::Suggestion);
    assert_eq!(
        text,
        "1. [high] Unchecked unwrap (src/a.rs:3): fix it\n\
         2. [high] Naming (src/a.rs:3): my call: call it `Cart`"
    );
    w.assert_stands(RoutedStatus::Raised);

    // The user changes one: only that one is told.
    let choices = AskAnswer::Findings(vec![
        (FindingAction::Fix, None),
        (FindingAction::Dismiss, None),
    ]);
    let decided = Engine::decide_raised(&w.store, &wf, "r1", Some(&choices)).unwrap();
    assert!(decided.report.is_some());
    let r = w.assert_stands(RoutedStatus::Changed);
    assert_eq!(
        r.decision.as_deref(),
        Some("2. [high] Naming (src/a.rs:3): leave it as it is")
    );
    let FleetItem::Review(copy) = w.copies().pop().unwrap().item else {
        panic!("a review")
    };
    assert_eq!(copy.findings[1].choice, Some(FindingAction::Dismiss));
}

#[test]
fn what_the_stack_owner_leaves_goes_to_the_user_after_one_reminder() {
    let mut w = World::new();
    let owner = w.owner.clone();
    w.ask(&question("q1"));
    let left = Effect::OwnerLeftWaiting {
        workflow_id: owner.clone(),
    };
    // Not while it works: the question may yet be answered in this round.
    assert!(w.engine.remind_owner(&w.store, &owner).unwrap().0.is_none());
    assert!(w.apply(&owner, &ended(TerminalKind::Reply)).contains(&left));
    let (turn, _) = w.engine.remind_owner(&w.store, &owner).unwrap();
    let (turn, _) = turn.expect("a reminder");
    assert!(
        turn.contains("- Slot 2 (\"Backend\"): Which store?"),
        "{turn}"
    );
    assert_eq!(w.state(&owner), WorkflowState::Running);
    w.assert_stands(RoutedStatus::WithOwner);

    assert!(w.apply(&owner, &ended(TerminalKind::Reply)).contains(&left));
    let (turn, fx) = w.engine.remind_owner(&w.store, &owner).unwrap();
    assert!(turn.is_none());
    assert!(!fx.is_empty());
    let r = w.assert_stands(RoutedStatus::Returned);
    assert!(r.why.unwrap().contains("without answering"));
    // The user's now, as any question is; the stack owner is told so.
    assert!(!w.store.workflow_facts(&w.wf).unwrap().with_owner);
    let late = w.answer(&text("SQLite", None)).unwrap_err();
    assert!(late.contains("The user has slot 2's question"), "{late}");
    let wf = w.wf.clone();
    let (d, _) = w.engine.answer(&w.store, &wf, "q1", "SQLite").unwrap();
    assert!(matches!(
        d,
        AnswerDelivery::Answer {
            by: AnsweredBy::User,
            ..
        }
    ));
    // It came back for a reason; the answer doesn't hide it.
    w.assert_stands(RoutedStatus::Returned);
}

#[test]
fn a_question_that_hasnt_reached_the_stack_owner_is_not_left() {
    let mut w = World::new();
    let (owner, wf) = (w.owner.clone(), w.wf.clone());
    w.apply(&wf, &question("q1"));
    // Its session is still starting: no reminder of what it never read.
    let (turn, fx) = w.engine.remind_owner(&w.store, &owner).unwrap();
    assert!(turn.is_none() && fx.is_empty());
}

#[test]
fn the_user_may_answer_instead_of_the_stack_owner() {
    let mut w = World::new();
    let wf = w.wf.clone();
    w.ask(&review("r1"));
    let fx = Engine::return_ask(&w.store, &wf, "r1", None).unwrap();
    assert!(fx.contains(&Effect::ShowFindings {
        workflow_id: wf.clone()
    }));
    let r = w.assert_stands(RoutedStatus::Returned);
    assert_eq!(r.why, None);
    // The question stays the user's: a second call changes nothing.
    assert!(
        Engine::return_ask(&w.store, &wf, "r1", Some("late"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_stack_owner_that_stops_leaves_its_questions_to_the_user() {
    type Stop = (&'static str, fn(&mut World));
    let stops: [Stop; 5] = [
        ("interrupted", |w| {
            let owner = w.owner.clone();
            w.apply(&owner, &ended(TerminalKind::Interrupted));
        }),
        ("failed", |w| {
            let owner = w.owner.clone();
            w.apply(&owner, &ended(TerminalKind::Error));
        }),
        ("closed its workflow", |w| {
            let owner = w.owner.clone();
            w.apply(
                &owner,
                &SidecarToApp::NodeOutcome(NodeOutcome {
                    outcome: Outcome {
                        kind: OutcomeKind::None,
                        r#ref: String::new(),
                        summary: "Done".into(),
                        follow_ups: vec![],
                        title: None,
                    },
                }),
            );
        }),
        ("was closed", |w| {
            let owner = w.owner.clone();
            w.engine.close_for_reuse(&w.store, &owner).unwrap();
        }),
        // An app restart settles every open workflow so.
        ("stopped", |w| w.engine.recover(&w.store).unwrap()),
    ];
    for (why, stop) in stops {
        let mut w = World::new();
        w.ask(&question("q1"));
        stop(&mut w);
        let (own, copy) = w.routed();
        assert_eq!(own.status, RoutedStatus::Returned, "{why}");
        assert!(own.why.as_ref().unwrap().contains(why), "{why}: {own:?}");
        assert_eq!(copy, Some(own), "{why}");
        assert_eq!(w.state(&w.wf), WorkflowState::AwaitingAnswer, "{why}");
    }
}

#[test]
fn questions_skip_a_stack_owner_that_cant_take_them() {
    let mut w = World::new();
    let (owner, wf) = (w.owner.clone(), w.wf.clone());
    w.engine.close_for_reuse(&w.store, &owner).unwrap();
    let fx = w.apply(&wf, &review("r1"));
    assert!(fx.iter().any(|e| matches!(e, Effect::ShowFindings { .. })));
    assert!(!fx.iter().any(|e| matches!(e, Effect::AskOwner { .. })));
    let (own, copy) = w.routed();
    assert_eq!(own.status, RoutedStatus::Returned);
    assert_eq!(
        own.why.as_deref(),
        Some("The stack owner closed its workflow.")
    );
    assert!(copy.is_none());
    // A slot in no fleet asks the user, as ever.
    let slot = w.slot_of(&wf);
    w.store.set_fleet_role(&slot.id, &FleetRole::None).unwrap();
    w.apply(&wf, &ended(TerminalKind::Interrupted));
    w.apply(&wf, &question("q2"));
    let nodes = w.store.nodes(&wf).unwrap();
    let NodePayload::Question(q) = &nodes.last().unwrap().payload else {
        panic!("a question")
    };
    assert!(q.routed.is_none());
}

#[test]
fn a_slot_that_goes_on_withdraws_its_question() {
    let mut w = World::new();
    let wf = w.wf.clone();
    w.ask(&question("q1"));
    w.apply(&wf, &ended(TerminalKind::Interrupted));
    w.assert_stands(RoutedStatus::Withdrawn);
    assert!(!w.store.workflow_facts(&wf).unwrap().with_owner);
}

#[test]
fn a_crashed_slot_hears_the_answer_in_a_new_session() {
    let mut w = World::new();
    let wf = w.wf.clone();
    w.ask(&question("q1"));
    w.engine
        .sidecar_exited(&w.store, &wf, Some("crashed"))
        .unwrap();
    w.assert_stands(RoutedStatus::WithOwner);
    w.engine.session_started(&wf);
    let d = w.answer(&text("SQLite", Some("Cost."))).unwrap();
    let AnswerDelivery::Turn(turn) = d else {
        panic!("{d:?}")
    };
    assert!(
        turn.contains("The stack owner's suggestion, to go on with"),
        "{turn}"
    );
}

#[test]
fn what_a_managed_slot_finishes_is_reported() {
    let mut w = World::new();
    let (owner, wf) = (w.owner.clone(), w.wf.clone());
    let reported = |fx: &[Effect]| {
        fx.iter().find_map(|e| match e {
            Effect::ReportToOwner { report, .. } => Some(report.clone()),
            _ => None,
        })
    };
    // Its answer in a round the stack owner (or its origin) started.
    let reply = SidecarToApp::NodeReply(NodeReply {
        reply: Reply {
            message: "It is `v2`.".into(),
        },
    });
    let fx = w.apply(&wf, &reply);
    assert_eq!(reported(&fx).unwrap().kind, FleetReportKind::Reply);
    w.apply(&wf, &ended(TerminalKind::Reply));
    // The user's own conversation with it stays theirs.
    w.engine
        .submit_prompt(&w.store, &wf, "Which version?", vec![], false)
        .unwrap();
    assert!(!w.store.workflow_facts(&wf).unwrap().reply_to_user);
    assert!(reported(&w.apply(&wf, &reply)).is_none());
    assert!(w.store.workflow_facts(&wf).unwrap().reply_to_user);
    w.apply(&wf, &ended(TerminalKind::Reply));

    let summary = SidecarToApp::NodeSummary(NodeSummary {
        summary: Summary {
            done: vec!["Built the API".into()],
            remaining: vec!["Docs".into()],
            follow_ups: vec![],
            notes: None,
        },
    });
    let report = reported(&w.apply(&wf, &summary)).unwrap();
    assert_eq!(
        report.text,
        "**Done**\n- Built the API\n\n**Remaining**\n- Docs"
    );
    let (turn, _) = w
        .engine
        .report_to_owner(&w.store, &wf, &owner, &report, &Delivery::Wake)
        .unwrap()
        .unwrap();
    assert!(turn.contains("finished a section"), "{turn}");
    assert!(turn.contains("`/tmp/api`"), "{turn}");
    assert_eq!(w.state(&owner), WorkflowState::Running);
    assert!(matches!(
        w.copies().pop().unwrap().item,
        FleetItem::Report(r) if r.kind == FleetReportKind::Summary
    ));
    // The stack owner's own summary goes to nobody.
    assert!(reported(&w.apply(&owner, &summary)).is_none());
}

#[test]
fn letting_go_of_a_fleet_frees_its_slots() {
    let w = World::new();
    let (a, b) = (w.slot_of(&w.owner), w.slot_of(&w.wf));
    assert_eq!(w.store.fleet_role(&a.id).unwrap(), FleetRole::Owner);
    assert_eq!(
        w.store.fleet_role(&b.id).unwrap(),
        FleetRole::Managed(a.id.clone())
    );
    assert_eq!(w.store.managed_slots(&a.id).unwrap().len(), 1);
    w.store.set_fleet_role(&a.id, &FleetRole::None).unwrap();
    assert_eq!(w.store.fleet_role(&b.id).unwrap(), FleetRole::None);
    assert!(w.store.managed_slots(&a.id).unwrap().is_empty());
}

#[test]
fn members_say_what_they_are_up_to() {
    let mut w = World::new();
    let status = |w: &World| {
        let (slot, wf) = (w.slot_of(&w.wf), w.store.workflow(&w.wf).unwrap());
        let facts = w.store.workflow_facts(&w.wf).unwrap();
        FleetMember::new(&slot, Some(&wf), &facts).status
    };
    let wf = w.wf.clone();
    assert_eq!(status(&w), MemberStatus::Working);
    w.ask(&question("q1"));
    assert_eq!(status(&w), MemberStatus::AskedOwner);
    assert!(status(&w).at_work());
    Engine::return_ask(&w.store, &wf, "q1", None).unwrap();
    assert_eq!(status(&w), MemberStatus::NeedsYou);
    assert!(!status(&w).at_work());
    w.apply(&wf, &ended(TerminalKind::Interrupted));
    assert_eq!(status(&w), MemberStatus::Idle);
}

#[test]
fn a_conversation_hears_when_its_part_changes() {
    use berth_core::fleet::standing;
    let f = World::new();
    let slot_of = |wf: &str| f.store.workflow(wf).unwrap().slot_id;
    let (owner_slot, managed_slot) = (slot_of(&f.owner), slot_of(&f.wf));
    let told = |slot: &str| standing(&f.store, slot, berth_protocol::Agent::Claude).unwrap();
    // Never told anything, and in no fleet: nothing to say.
    let lone = berth_core::Standing::None;
    assert_eq!(lone.news(None), None);
    assert_eq!(lone.news(Some("none")), None);
    // The stack owner hears which slots it manages, once.
    let owner = told(&owner_slot);
    let news = owner.news(None).unwrap();
    assert!(news.contains("made this slot the stack owner"), "{news}");
    assert!(news.contains("\n- Slot 2: \""), "{news}");
    assert_eq!(owner.news(Some(&owner.key())), None);
    assert!(owner.knows(&managed_slot) && !owner.knows(&owner_slot));
    let managed = told(&managed_slot);
    assert!(
        managed
            .news(None)
            .unwrap()
            .contains("Your stack owner is the agent in Slot 1"),
    );
    // Released, each is told so.
    f.store
        .set_fleet_role(&managed_slot, &FleetRole::None)
        .unwrap();
    let changed = told(&owner_slot).news(Some(&owner.key())).unwrap();
    assert!(changed.starts_with("The slots you manage changed."));
    let left = told(&managed_slot).news(Some(&managed.key())).unwrap();
    assert!(left.contains("in no fleet any more"), "{left}");
    // An agent that can't be in a fleet is told of none.
    assert_eq!(
        standing(&f.store, &owner_slot, berth_protocol::Agent::Codex).unwrap(),
        berth_core::Standing::None
    );
}
