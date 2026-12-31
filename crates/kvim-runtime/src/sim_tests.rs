//! The seeded simulation of the worker service.
//!
//! One seed drives one run: the order of submissions, cancellations, and
//! completions of background jobs against one `Runtime`. The jobs park on
//! channels that the simulator owns, so a job completes only when a step
//! releases it. After every step the simulator waits until the runtime shows
//! the effects of that step, and then it checks the invariants:
//!
//! - every accepted request produces exactly one event;
//! - a submission is refused as saturated if and only if the running jobs hold
//!   every worker permit;
//! - an event carries the value of its own job, and a cancelled optional job
//!   never reports a value;
//! - a committing job that started reports its actual value after a
//!   cancellation;
//! - the publication gate accepts only the newest request of a slot, so no
//!   obsolete result is applied.
//!
//! A failing run prints its seed. `KVIM_SIM_SEED=<seed>` replays one seed, and
//! `KVIM_SIM_SEEDS=<count>` explores the seeds 0 to `count - 1`. See
//! `docs/architecture.md`.

use std::sync::mpsc::{Receiver, Sender, channel};

use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::{RngCore, SeedableRng};
use tokio_util::sync::CancellationToken;

use super::{
    PublicationGate, RequestHandle, RequestId, RequestSlot, Runtime, RuntimeError, RuntimeEvent,
    RuntimeLimits, SaturatedResource, SubmitError,
};

/// The seeds of one run of the suite. A seed that once failed stays here, with
/// the code revision that fixed it. The seeds are fixed, so a failure replays
/// (D-021).
const SEEDS: [u64; 16] = [
    1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 233, 377, 610, 987, 1597,
];

/// The steps of one run. The seeds reach the states that the coverage checks
/// name, so the count rests on those states (D-021).
const STEPS_MAX: usize = 160;

/// The publication slots of one run. Two slots show a superseded request and
/// an independent one. The coverage checks name the states that they reach
/// (D-021).
const SLOTS: u32 = 2;

/// The largest number of worker permits of one run. One permit makes every
/// second submission saturated. The coverage checks name the states that the
/// seeds reach (D-021).
const WORKERS_MAX: usize = 3;

/// The yields that one wait may spend before the run reports a hang.
const SETTLE_YIELDS_MAX: usize = 5_000_000;

/// What one simulated job does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    /// A job that commits nothing, so a cancellation may drop it.
    Optional,
    /// A job that commits, so a started one reports its own value.
    Committing,
    /// An optional job that panics when it is released.
    Panicking,
}

/// The channels that connect the simulator to one parked job.
struct Seam {
    entered: Receiver<()>,
    release: Sender<()>,
    done: Receiver<()>,
}

/// One accepted request and what the simulator knows about it.
struct Record {
    handle: RequestHandle,
    kind: Kind,
    value: u32,
    seam: Seam,
    started: bool,
    released: bool,
    finished: bool,
    cancelled: bool,
    delivered: bool,
}

/// The facts that a set of runs must reach, so a gentle simulator fails.
#[derive(Debug, Default)]
struct Coverage {
    saturated: usize,
    superseded_results: usize,
    cancelled_optional: usize,
    cancelled_committing_that_started: usize,
    panicking: usize,
    applied: usize,
}

/// The state of one run.
struct Simulation {
    seed: u64,
    rng: ChaCha8Rng,
    workers: usize,
    runtime: Option<Runtime<u32>>,
    events: super::EventReceiver<u32>,
    gate: PublicationGate,
    records: Vec<Record>,
    /// The newest request of each slot, as the gate must report it.
    newest: [Option<usize>; SLOTS as usize],
    /// The last request that the simulator applied for each slot.
    last_applied: [Option<usize>; SLOTS as usize],
    /// The requests whose event the runtime must publish before the next step.
    must_arrive: Vec<usize>,
    trace: Vec<String>,
    coverage: Coverage,
}

impl Simulation {
    fn new(seed: u64) -> Self {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let workers = 1 + usize::try_from(rng.next_u64() % WORKERS_MAX as u64).unwrap();
        let limits = RuntimeLimits::new(workers, 1).expect("both counts are nonzero");
        let (runtime, events) = Runtime::<u32>::with_limits(limits);
        Self {
            seed,
            rng,
            workers,
            runtime: Some(runtime),
            events,
            gate: PublicationGate::default(),
            records: Vec::new(),
            newest: [None; SLOTS as usize],
            last_applied: [None; SLOTS as usize],
            must_arrive: Vec::new(),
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

    /// The worker permits that the unfinished jobs hold.
    fn held(&self) -> usize {
        self.records
            .iter()
            .filter(|record| record.started && !record.finished)
            .count()
    }

    fn runtime(&self) -> &Runtime<u32> {
        self.runtime
            .as_ref()
            .expect("the runtime runs until the end")
    }

    /// One step of the run.
    async fn step(&mut self) {
        let started: Vec<usize> = (0..self.records.len())
            .filter(|index| {
                let record = &self.records[*index];
                record.started && !record.released
            })
            .collect();
        let choice = self.pick(10);
        if choice < 5 || (started.is_empty() && choice < 8) {
            self.submit().await;
        } else if choice < 8 {
            let index = started[self.pick(started.len())];
            self.release(index).await;
        } else {
            let slot = u32::try_from(self.pick(SLOTS as usize)).unwrap();
            self.cancel_slot(slot);
        }
        self.settle().await;
    }

    async fn submit(&mut self) {
        let slot_number = u32::try_from(self.pick(SLOTS as usize)).unwrap();
        let kind = match self.pick(6) {
            0..=2 => Kind::Optional,
            3..=4 => Kind::Committing,
            _ => Kind::Panicking,
        };
        let value = u32::try_from(self.records.len()).unwrap() + 1000;
        let held = self.held();
        let root = self.runtime().cancellation_root();
        let handle = self.gate.begin(RequestSlot::new(slot_number), &root);
        // The gate cancelled the request that this one displaces.
        if let Some(prior) = self.newest[slot_number as usize] {
            self.mark_cancelled(prior);
        }
        let (entered_sender, entered) = channel();
        let (release, released) = channel::<()>();
        let (done_sender, done) = channel();
        let job = move |_: CancellationToken| {
            entered_sender
                .send(())
                .expect("the simulator waits for this report");
            let _ = released.recv();
            let _guard = DoneOnDrop(done_sender);
            if kind == Kind::Panicking {
                // `resume_unwind` runs no panic hook, so a run prints no noise.
                std::panic::resume_unwind(Box::new("simulated job failure"));
            }
            value
        };
        let result = match kind {
            Kind::Committing => self
                .runtime()
                .submit_committing_worker(handle.clone(), None, job),
            Kind::Optional | Kind::Panicking => {
                self.runtime().submit_worker(handle.clone(), None, job)
            }
        };
        let accepted = result.is_ok();
        self.trace
            .push(format!("submit slot {slot_number} {kind:?} -> {result:?}"));
        match result {
            Ok(()) => {
                if held >= self.workers {
                    self.fail("the runtime accepted a job while every permit was held");
                }
                let index = self.records.len();
                self.records.push(Record {
                    handle,
                    kind,
                    value,
                    seam: Seam {
                        entered,
                        release,
                        done,
                    },
                    started: false,
                    released: false,
                    finished: false,
                    cancelled: false,
                    delivered: false,
                });
                self.newest[slot_number as usize] = Some(index);
                self.wait_until_started(index).await;
            }
            Err(SubmitError::Saturated(SaturatedResource::Workers)) => {
                self.coverage.saturated += 1;
                if held < self.workers {
                    self.fail("the runtime refused a job although a permit was free");
                }
                // A refused request is no request, and the gate holds it as the
                // newest of its slot only until the next one.
                self.newest[slot_number as usize] = None;
            }
            Err(other) => self.fail(&format!("an unexpected refusal: {other:?}")),
        }
        assert!(accepted || self.newest[slot_number as usize].is_none());
    }

    fn mark_cancelled(&mut self, index: usize) {
        let record = &mut self.records[index];
        if record.cancelled || record.delivered {
            return;
        }
        record.cancelled = true;
        if record.kind != Kind::Committing && !record.delivered {
            // The select of an optional job ends at the cancellation.
            self.must_arrive.push(index);
        }
    }

    fn cancel_slot(&mut self, slot: u32) {
        self.trace.push(format!("cancel slot {slot}"));
        self.gate.cancel_slot(RequestSlot::new(slot));
        if let Some(index) = self.newest[slot as usize].take() {
            self.mark_cancelled(index);
        }
    }

    async fn wait_until_started(&mut self, index: usize) {
        for _ in 0..SETTLE_YIELDS_MAX {
            if self.records[index].seam.entered.try_recv().is_ok() {
                self.records[index].started = true;
                return;
            }
            tokio::task::yield_now().await;
        }
        self.fail("an accepted job never started");
    }

    async fn release(&mut self, index: usize) {
        self.trace.push(format!("release job {index}"));
        self.records[index].released = true;
        self.records[index]
            .seam
            .release
            .send(())
            .expect("the parked job waits for its release");
        for _ in 0..SETTLE_YIELDS_MAX {
            if self.records[index].seam.done.try_recv().is_ok() {
                self.records[index].finished = true;
                if !self.records[index].delivered {
                    self.must_arrive.push(index);
                }
                return;
            }
            tokio::task::yield_now().await;
        }
        self.fail("a released job never finished");
    }

    /// Waits until the runtime shows every effect of the last step, and checks
    /// each event on its arrival.
    async fn settle(&mut self) {
        for _ in 0..SETTLE_YIELDS_MAX {
            while let Ok(event) = self.events.try_recv() {
                self.receive(&event);
            }
            let arrived = self
                .must_arrive
                .iter()
                .all(|index| self.records[*index].delivered);
            let permits_free = self.runtime().has_free_worker() == (self.held() < self.workers);
            if arrived && permits_free {
                self.must_arrive.clear();
                return;
            }
            tokio::task::yield_now().await;
        }
        self.fail("the runtime never showed the effects of the last step");
    }

    fn index_of(&self, id: RequestId) -> usize {
        self.records
            .iter()
            .position(|record| record.handle.id() == id)
            .unwrap_or_else(|| self.fail("an event names a request that was never accepted"))
    }

    fn receive(&mut self, event: &RuntimeEvent<u32>) {
        let index = self.index_of(event.request.id());
        self.trace.push(format!(
            "event job {index}: {}",
            match &event.result {
                Ok(value) => format!("value {value}"),
                Err(RuntimeError::WorkerFailure(_)) => "worker failure".to_owned(),
                Err(error) => format!("{error:?}"),
            }
        ));
        let (kind, value, released, cancelled, delivered, slot) = {
            let record = &self.records[index];
            (
                record.kind,
                record.value,
                record.released,
                record.cancelled,
                record.delivered,
                record.handle.slot(),
            )
        };
        if delivered {
            self.fail("a request produced two events");
        }
        self.records[index].delivered = true;
        match &event.result {
            Ok(got) => {
                if *got != value || !released || kind == Kind::Panicking {
                    self.fail("an event carries the value of another job or an unreleased job");
                }
                if cancelled && kind != Kind::Committing {
                    self.fail("a cancelled optional job reported a value");
                }
                if cancelled {
                    self.coverage.cancelled_committing_that_started += 1;
                }
            }
            Err(RuntimeError::Cancelled) => {
                if !cancelled || kind == Kind::Committing {
                    self.fail("a request was cancelled without a cancellation");
                }
                self.coverage.cancelled_optional += 1;
            }
            Err(RuntimeError::WorkerFailure(_)) => {
                if kind != Kind::Panicking || !released || cancelled {
                    self.fail("a job failed that was not told to panic");
                }
                self.coverage.panicking += 1;
            }
            Err(other) => self.fail(&format!("an unexpected failure: {other:?}")),
        }
        // The event loop applies a value only while the gate accepts it.
        let accepted = self.gate.accepts(&event.request);
        let slot_index = slot_number(slot);
        let newest = self.newest[slot_index] == Some(index);
        if accepted != newest {
            self.fail("the gate and the simulator disagree about the newest request");
        }
        if event.result.is_ok() {
            if accepted {
                if self.last_applied[slot_index].is_some_and(|last| last > index) {
                    self.fail("an older result was applied after a newer one");
                }
                self.last_applied[slot_index] = Some(index);
                self.coverage.applied += 1;
            } else {
                self.coverage.superseded_results += 1;
            }
        }
    }

    /// Ends the run: releases every parked job, shuts the runtime down, and
    /// checks that every accepted request got its one event.
    async fn finish(&mut self) {
        loop {
            let parked: Vec<usize> = (0..self.records.len())
                .filter(|index| {
                    let record = &self.records[*index];
                    record.started && !record.released
                })
                .collect();
            if parked.is_empty() {
                break;
            }
            let index = parked[self.pick(parked.len())];
            self.release(index).await;
            self.settle().await;
        }
        let runtime = self.runtime.take().expect("the runtime runs until the end");
        runtime.shutdown().await;
        while let Ok(event) = self.events.try_recv() {
            self.receive(&event);
        }
        let silent = self
            .records
            .iter()
            .filter(|record| !record.delivered)
            .count();
        if silent != 0 {
            self.fail(&format!("{silent} accepted requests produced no event"));
        }
    }
}

/// Sends the finish report of a job when its closure ends, also by a panic.
struct DoneOnDrop(Sender<()>);

impl Drop for DoneOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

fn slot_number(slot: RequestSlot) -> usize {
    (0..SLOTS)
        .find(|number| RequestSlot::new(*number) == slot)
        .map(|number| number as usize)
        .expect("the simulator creates only its own slots")
}

/// Runs one seed and returns the step trace.
async fn run(seed: u64, coverage: &mut Coverage) -> Vec<String> {
    let mut simulation = Simulation::new(seed);
    for _ in 0..STEPS_MAX {
        simulation.step().await;
    }
    simulation.finish().await;
    let Coverage {
        saturated,
        superseded_results,
        cancelled_optional,
        cancelled_committing_that_started,
        panicking,
        applied,
    } = &simulation.coverage;
    coverage.saturated += saturated;
    coverage.superseded_results += superseded_results;
    coverage.cancelled_optional += cancelled_optional;
    coverage.cancelled_committing_that_started += cancelled_committing_that_started;
    coverage.panicking += panicking;
    coverage.applied += applied;
    simulation.trace
}

/// The seeds of this run: the fixed list, or the environment's choice.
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

#[tokio::test]
async fn the_worker_service_keeps_its_invariants_under_every_seed() {
    let mut coverage = Coverage::default();
    for seed in seeds() {
        let _ = run(seed, &mut coverage).await;
    }
    // Each fault and each rare state must occur in the set of runs. A gentle
    // simulator would pass the invariants and prove nothing.
    assert!(
        coverage.saturated > 0,
        "no run saturated the workers: {coverage:?}"
    );
    assert!(
        coverage.superseded_results > 0,
        "no run superseded a result: {coverage:?}"
    );
    assert!(
        coverage.cancelled_optional > 0,
        "no run cancelled an optional job: {coverage:?}"
    );
    assert!(
        coverage.cancelled_committing_that_started > 0,
        "no run cancelled a committing job after its start: {coverage:?}"
    );
    assert!(coverage.panicking > 0, "no run failed a job: {coverage:?}");
    assert!(
        coverage.applied > 0,
        "no run applied a result: {coverage:?}"
    );
}

#[tokio::test]
async fn one_seed_replays_the_same_run() {
    let mut first = Coverage::default();
    let mut second = Coverage::default();
    let trace = run(SEEDS[0], &mut first).await;
    let replay = run(SEEDS[0], &mut second).await;
    assert_eq!(trace, replay, "the seed {} replays differently", SEEDS[0]);
    assert!(trace.len() > STEPS_MAX / 2, "the run took its steps");
}
