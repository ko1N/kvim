//! The seeded simulation of one language session over the in-memory server.
//!
//! One seed drives one run: edits of the buffer, queries of the editor, and
//! answers of the server in any order. The server answers late, twice, with an
//! error, or never, and the editor withdraws requests and asks again. The
//! clock is paused, so a wait that ends only by silence is deterministic: the
//! simulator reads until the session and the server both have nothing left.
//!
//! The invariants, checked after every step:
//!
//! - every query ends with exactly one outcome, and none ends without a query;
//! - an applied answer belongs to the newest buffer revision, so no obsolete
//!   result is applied;
//! - a query for an obsolete revision never reaches the server and ends with
//!   [`LspError::StaleVersion`];
//! - a withdrawn query never ends with an answer, and a second answer of the
//!   server to one request changes nothing.
//!
//! A failing run prints its seed. `KVIM_SIM_SEED=<seed>` replays one seed, and
//! `KVIM_SIM_SEEDS=<count>` explores the seeds 0 to `count - 1`. See
//! `docs/architecture.md`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::{RngCore, SeedableRng};
use serde_json::{Value, json};
use tokio::time;

use kvim_core::{BufferVersion, EditTransaction, TextBuffer, TextChange};
use kvim_lsp::{DocumentPosition, LspError};

use crate::mock::{DOCUMENT, Harness, MockServer, connected};
use crate::{LanguageOutcome, LanguageRequestId, content_changes};

/// The seeds of one run of the suite. A seed that once failed stays here. The seeds
/// are fixed, so a failure replays (D-021).
const SEEDS: [u64; 16] = [
    1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 233, 377, 610, 987, 1597,
];

/// The steps of one run. The seeds reach the states that the coverage checks
/// name, so the count rests on those states (D-021).
const STEPS_MAX: usize = 120;

/// The virtual time of one silence probe. The clock is paused, so the probe
/// ends as soon as every task of the session is idle.
const SILENCE: Duration = Duration::from_millis(1);

/// What one query asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Hover,
    Definition,
    Format,
}

impl Kind {
    const fn method(self) -> &'static str {
        match self {
            Self::Hover => "textDocument/hover",
            Self::Definition => "textDocument/definition",
            Self::Format => "textDocument/formatting",
        }
    }
}

/// One query of the editor and what became of it.
struct Query {
    request: LanguageRequestId,
    kind: Kind,
    /// Whether the query named a revision that was already obsolete.
    stale_at_ask: bool,
    withdrawn: bool,
    outcome: Option<String>,
}

/// One request that the session sent to the server.
struct Sent {
    id: Value,
    kind: Kind,
    query: usize,
    answered: bool,
}

/// The facts that a set of runs must reach.
#[derive(Debug, Default)]
struct Coverage {
    applied: usize,
    stale_at_ask: usize,
    stale_answer_dropped: usize,
    withdrawn: usize,
    superseded: usize,
    duplicate_answers: usize,
    late_answers: usize,
    error_answers: usize,
}

struct Simulation {
    seed: u64,
    rng: ChaCha8Rng,
    harness: Harness,
    server: MockServer,
    text: TextBuffer,
    versions: Vec<BufferVersion>,
    queries: Vec<Query>,
    sent: Vec<Sent>,
    trace: Vec<String>,
    coverage: Coverage,
}

impl Simulation {
    async fn new(seed: u64) -> Self {
        let (harness, mut server) = connected();
        server.handshake().await;
        let text = TextBuffer::from_text("fn main() {}\n", kvim_core::BufferBytesMax::default())
            .expect("the text is small");
        harness
            .handle()
            .open(
                Path::new(DOCUMENT),
                text.version(),
                Arc::from("fn main() {}\n"),
            )
            .expect("the queue is empty");
        server.expect("textDocument/didOpen").await;
        Self {
            seed,
            rng: ChaCha8Rng::seed_from_u64(seed),
            harness,
            server,
            versions: vec![text.version()],
            text,
            queries: Vec::new(),
            sent: Vec::new(),
            trace: Vec::new(),
            coverage: Coverage::default(),
        }
    }

    fn fail(&self, message: &str) -> ! {
        let tail: Vec<&String> = self.trace.iter().rev().take(12).rev().collect();
        panic!(
            "simulation seed {} failed: {message}\nlast steps: {tail:#?}",
            self.seed
        );
    }

    fn pick(&mut self, bound: usize) -> usize {
        usize::try_from(self.rng.next_u64() % bound as u64).unwrap()
    }

    async fn step(&mut self) {
        match self.pick(12) {
            0..=1 => self.edit().await,
            2..=4 => self.ask().await,
            5 => self.withdraw(),
            6..=9 => self.answer().await,
            10 => self.duplicate_answer().await,
            _ => self.answer_cancelled().await,
        }
        self.settle().await;
    }

    async fn edit(&mut self) {
        let cursor = self.text.char_position(0).expect("the position exists");
        let transaction = EditTransaction::single(cursor, TextChange::insert(cursor, "// note\n"));
        let before = self.text.clone();
        let changes = content_changes(&before, &transaction)
            .unwrap()
            .expect("one change stays in bounds");
        let version = self
            .text
            .apply(transaction)
            .expect("the position fits the buffer");
        self.versions.push(version);
        self.trace
            .push(format!("edit -> revision {}", self.versions.len()));
        self.harness
            .handle()
            .change(Path::new(DOCUMENT), version, changes)
            .expect("the queue holds the change");
    }

    async fn ask(&mut self) {
        let kind = match self.pick(3) {
            0 => Kind::Hover,
            1 => Kind::Definition,
            _ => Kind::Format,
        };
        let current = *self.versions.last().expect("the document is open");
        // One query in four names an obsolete revision when one exists.
        let stale_at_ask = self.versions.len() > 1 && self.pick(4) == 0;
        let version = if stale_at_ask {
            let older = self.pick(self.versions.len() - 1);
            self.versions[older]
        } else {
            current
        };
        let position = DocumentPosition::new(0, 0);
        let handle = self.harness.handle();
        let result = match kind {
            Kind::Hover => handle.hover(Path::new(DOCUMENT), version, position),
            Kind::Definition => handle.definition(Path::new(DOCUMENT), version, position),
            Kind::Format => handle.format(Path::new(DOCUMENT), version),
        };
        let request = result.expect("the queue holds the query");
        self.trace.push(format!(
            "ask {kind:?} id {} stale {stale_at_ask}",
            request.get()
        ));
        if stale_at_ask {
            self.coverage.stale_at_ask += 1;
        }
        self.queries.push(Query {
            request,
            kind,
            stale_at_ask,
            withdrawn: false,
            outcome: None,
        });
    }

    fn withdraw(&mut self) {
        let open: Vec<usize> = (0..self.queries.len())
            .filter(|index| self.queries[*index].outcome.is_none())
            .collect();
        if open.is_empty() {
            return;
        }
        let index = open[self.pick(open.len())];
        let request = self.queries[index].request;
        self.trace.push(format!("withdraw id {}", request.get()));
        // A withdrawal ends this request and every earlier one of the handle.
        for query in &mut self.queries {
            if query.request <= request && query.outcome.is_none() {
                query.withdrawn = true;
                self.coverage.withdrawn += 1;
            }
        }
        self.harness.handle().withdraw(request);
    }

    /// Answers one request that the server still owes.
    async fn answer(&mut self) {
        let owed: Vec<usize> = (0..self.sent.len())
            .filter(|index| !self.sent[*index].answered)
            .collect();
        if owed.is_empty() {
            return;
        }
        let index = owed[self.pick(owed.len())];
        self.sent[index].answered = true;
        let (id, kind, query) = {
            let sent = &self.sent[index];
            (sent.id.clone(), sent.kind, sent.query)
        };
        if self.queries[query].withdrawn || self.queries[query].outcome.is_some() {
            self.coverage.late_answers += 1;
        }
        if self.pick(5) == 0 {
            self.trace.push(format!("server errors id {id}"));
            self.coverage.error_answers += 1;
            self.server
                .send(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32603, "message": "simulated failure" },
                }))
                .await;
            return;
        }
        self.trace.push(format!("server answers id {id}"));
        let result = match kind {
            Kind::Hover => json!({ "contents": "simulated" }),
            Kind::Definition => Value::Null,
            Kind::Format => json!([]),
        };
        self.server.respond(&id, result).await;
    }

    /// Sends one more answer for a request that the server already answered.
    async fn duplicate_answer(&mut self) {
        let done: Vec<usize> = (0..self.sent.len())
            .filter(|index| self.sent[*index].answered)
            .collect();
        if done.is_empty() {
            return;
        }
        let chosen = done[self.pick(done.len())];
        let id = self.sent[chosen].id.clone();
        self.trace.push(format!("server answers id {id} again"));
        self.coverage.duplicate_answers += 1;
        self.server.respond(&id, Value::Null).await;
    }

    /// Answers a request that the session already cancelled.
    async fn answer_cancelled(&mut self) {
        self.answer().await;
    }

    /// Reads what the session sent, and what the session reports, until both
    /// are silent.
    async fn settle(&mut self) {
        loop {
            let mut moved = false;
            while let Ok(message) = time::timeout(SILENCE, self.server.read_message()).await {
                moved = true;
                self.read_server_message(&message);
            }
            while let Ok(event) = time::timeout(SILENCE, self.harness.next_event()).await {
                moved = true;
                self.receive(event.outcome);
            }
            if !moved {
                return;
            }
        }
    }

    fn read_server_message(&mut self, message: &Value) {
        let method = message["method"].as_str().unwrap_or_default();
        let kind = [Kind::Hover, Kind::Definition, Kind::Format]
            .into_iter()
            .find(|kind| kind.method() == method);
        if let Some(kind) = kind {
            // The newest unanswered query of this kind that the server has not
            // seen yet is the one that the message carries.
            let seen: Vec<usize> = self.sent.iter().map(|sent| sent.query).collect();
            let query = (0..self.queries.len())
                .filter(|index| self.queries[*index].kind == kind && !seen.contains(index))
                .find(|index| !self.queries[*index].stale_at_ask)
                .unwrap_or_else(|| self.fail("the session sent a request that nobody asked"));
            if self.queries[query].stale_at_ask {
                self.fail("the session sent a query for an obsolete revision");
            }
            self.trace
                .push(format!("session sent {method} id {}", message["id"]));
            self.sent.push(Sent {
                id: message["id"].clone(),
                kind,
                query,
                answered: false,
            });
        } else if method == "$/cancelRequest" {
            self.coverage.superseded += 1;
            self.trace
                .push(format!("session cancels id {}", message["params"]["id"]));
        }
    }

    fn receive(&mut self, outcome: LanguageOutcome) {
        let current = *self.versions.last().expect("the document is open");
        let (request, applied) = match &outcome {
            LanguageOutcome::Hover {
                request, revision, ..
            }
            | LanguageOutcome::Definition {
                request, revision, ..
            } => (*request, Some(*revision == current.into())),
            LanguageOutcome::Formatting { request, .. } => (*request, Some(true)),
            LanguageOutcome::Failed {
                request: Some(request),
                ..
            } => (*request, None),
            _ => return,
        };
        let name = format!("{outcome:?}");
        self.trace.push(format!(
            "outcome id {}: {}",
            request.get(),
            &name[..name.len().min(40)]
        ));
        let Some(index) = self
            .queries
            .iter()
            .position(|query| query.request == request)
        else {
            self.fail("an outcome names a request that nobody asked");
        };
        if self.queries[index].outcome.is_some() {
            self.fail("a request ended twice");
        }
        match (&outcome, applied) {
            (_, Some(current_revision)) => {
                if !current_revision {
                    self.fail("an answer of an obsolete revision was applied");
                }
                if self.queries[index].stale_at_ask {
                    self.fail("a query for an obsolete revision produced an answer");
                }
                if self.queries[index].withdrawn {
                    self.fail("a withdrawn query produced an answer");
                }
                self.coverage.applied += 1;
            }
            (LanguageOutcome::Failed { error, .. }, None) => {
                if self.queries[index].stale_at_ask && !matches!(error, LspError::StaleVersion) {
                    self.fail("a query for an obsolete revision failed for another reason");
                }
                if matches!(error, LspError::StaleVersion) && !self.queries[index].stale_at_ask {
                    self.coverage.stale_answer_dropped += 1;
                }
            }
            _ => {}
        }
        self.queries[index].outcome = Some(name);
    }

    /// Ends the run: withdraws every open query and checks that each one ended.
    async fn finish(&mut self) {
        if let Some(last) = self.queries.last() {
            let request = last.request;
            self.harness.handle().withdraw(request);
            for query in &mut self.queries {
                if query.outcome.is_none() {
                    query.withdrawn = true;
                }
            }
        }
        self.settle().await;
        let open = self
            .queries
            .iter()
            .filter(|query| query.outcome.is_none())
            .count();
        if open != 0 {
            self.fail(&format!("{open} queries ended without an outcome"));
        }
    }
}

async fn run(seed: u64, coverage: &mut Coverage) -> Vec<String> {
    let mut simulation = Simulation::new(seed).await;
    for _ in 0..STEPS_MAX {
        simulation.step().await;
    }
    simulation.finish().await;
    let found = &simulation.coverage;
    coverage.applied += found.applied;
    coverage.stale_at_ask += found.stale_at_ask;
    coverage.stale_answer_dropped += found.stale_answer_dropped;
    coverage.withdrawn += found.withdrawn;
    coverage.superseded += found.superseded;
    coverage.duplicate_answers += found.duplicate_answers;
    coverage.late_answers += found.late_answers;
    coverage.error_answers += found.error_answers;
    simulation.trace
}

fn seeds() -> Vec<u64> {
    if let Some(seed) = std::env::var("KVIM_SIM_SEED")
        .ok()
        .and_then(|text| text.parse().ok())
    {
        return vec![seed];
    }
    if let Some(count) = std::env::var("KVIM_SIM_SEEDS")
        .ok()
        .and_then(|text| text.parse::<u64>().ok())
    {
        return (0..count).collect();
    }
    SEEDS.to_vec()
}

#[tokio::test(start_paused = true)]
async fn the_language_session_keeps_its_invariants_under_every_seed() {
    let mut coverage = Coverage::default();
    for seed in seeds() {
        let _ = run(seed, &mut coverage).await;
    }
    assert!(
        coverage.applied > 0,
        "no run applied an answer: {coverage:?}"
    );
    assert!(
        coverage.stale_at_ask > 0,
        "no run asked for a stale revision: {coverage:?}"
    );
    assert!(
        coverage.stale_answer_dropped > 0,
        "no run dropped an answer of a changed buffer: {coverage:?}"
    );
    assert!(
        coverage.withdrawn > 0,
        "no run withdrew a query: {coverage:?}"
    );
    assert!(
        coverage.superseded > 0,
        "no run cancelled a request: {coverage:?}"
    );
    assert!(
        coverage.duplicate_answers > 0,
        "no run answered twice: {coverage:?}"
    );
    assert!(
        coverage.late_answers > 0,
        "no run answered late: {coverage:?}"
    );
    assert!(
        coverage.error_answers > 0,
        "no run answered with an error: {coverage:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn one_seed_replays_the_same_run() {
    let mut first = Coverage::default();
    let mut second = Coverage::default();
    let trace = run(SEEDS[0], &mut first).await;
    let replay = run(SEEDS[0], &mut second).await;
    assert_eq!(trace, replay, "the seed {} replays differently", SEEDS[0]);
    assert!(trace.len() > STEPS_MAX / 2, "the run took its steps");
}
