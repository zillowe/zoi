//! Downloading, verifying and installing packages as one pipeline.
//!
//! Each package goes download → verify → install as soon as its archive is
//! ready and the packages it depends on are installed. There is no barrier
//! between dependency levels: a package whose archive arrived early installs
//! while others are still downloading, and a slow download only holds back
//! the packages that depend on it.
//!
//! With [`Gate::VerifyFirst`] (system scope) nothing is installed before
//! every archive is downloaded and verified and a final check over all of
//! them passed; the installs then still follow the dependency order without
//! barriers. The check can say which packages need not wait for others (see
//! [`crate::order`]).
//!
//! Of the packages that can be installed, the one is taken that most work
//! waits for.
//!
//! The first failure stops the pipeline: nothing new is prepared or
//! installed, the installs already running finish, and the caller rolls back
//! what was installed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Condvar, Mutex, PoisonError};

use anyhow::anyhow;
pub use zoi_core::process::{
    install_started, note_install_started, request_stop, reset_stop,
    stop_requested
};
use zoi_core::progress::Code;

/// Where a package is prepared (downloaded and verified, or built).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    /// A registry download, on the `download_jobs` threads: downloads wait
    /// on the network, so more of them run at once than installs.
    Download,
    /// A build or a local archive, on the `jobs` threads that also install.
    Jobs,
    /// Prepared and installed together on the calling thread, once its
    /// dependencies are installed (a build whose thread-local cycle guard
    /// has to follow the caller).
    Caller
}

/// When installing may start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Each package installs as soon as it is prepared and its dependencies
    /// are installed (user and project scope).
    Overlap,
    /// Nothing installs before every package is prepared and the pipeline's
    /// `verify` step passed: the system is not changed before everything
    /// was verified (system scope). Installs then follow the dependency
    /// order without barriers.
    VerifyFirst,
    /// Nothing is installed at all: the `install` step only takes what was
    /// prepared, for a later pipeline. Being asked to stop ends Zoi at once.
    PrepareOnly
}

impl Gate {
    /// The gate for installing into `scope`: [`Gate::VerifyFirst`] for the
    /// system, [`Gate::Overlap`] otherwise.
    #[must_use]
    pub fn for_scope(scope: zoi_core::types::Scope) -> Self {
        if scope == zoi_core::types::Scope::System {
            Self::VerifyFirst
        } else {
            Self::Overlap
        }
    }
}

/// One package of the pipeline.
#[derive(Debug, Clone)]
pub struct Task {
    /// The package's id (its dependency graph node id).
    pub id: String,
    /// The ids of the packages it depends on. Ids that are not tasks of the
    /// pipeline (already installed packages) order nothing.
    pub deps: Vec<String>,
    /// Where it is prepared.
    pub lane: Lane,
    /// How much there is to install, in bytes (0 when that is not known).
    pub size: u64
}

/// What packages are installed after, by their ids.
pub type Order = BTreeMap<String, BTreeSet<String>>;

/// A package that failed (`id`), or a failure of the pipeline itself
/// (`id` is `None`: the final verification, or packages that can never be
/// ordered).
#[derive(Debug)]
pub struct Failure {
    /// The package that failed, if the failure is one package's.
    pub id: Option<String>,
    /// What went wrong.
    pub error: anyhow::Error
}

/// One error out of the failures [`run`] returned, naming each failed
/// package.
#[must_use]
pub fn failures_to_error(failures: Vec<Failure>) -> anyhow::Error {
    let mut failures = failures.into_iter();
    let Some(first) = failures.next() else {
        return anyhow!("the install pipeline failed");
    };
    let describe = |failure: &Failure| match &failure.id {
        Some(id) => format!("{id}: {:#}", failure.error),
        None => format!("{:#}", failure.error)
    };
    let code = Code::of(&first.error);
    let rest: Vec<String> = failures.map(|f| describe(&f)).collect();
    if rest.is_empty() {
        return match first.id {
            Some(id) => first.error.context(format!("failed to install {id}")),
            None => first.error
        };
    }
    let error = anyhow!("{}\n  {}", describe(&first), rest.join("\n  "));
    match code {
        Some(code) => code.mark(error),
        None => error
    }
}

/// How many threads the pipeline runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Workers {
    /// Threads downloading ([`Lane::Download`]).
    pub downloads: usize,
    /// Threads building and installing; the calling thread is one of them.
    pub jobs: usize,
    /// How many packages are installed at once, on these threads and on
    /// others that only install.
    pub installs: usize
}

impl Workers {
    /// The `download_jobs` and `jobs` settings (`jobs: 0` means one per
    /// CPU). Without a setting there are 3 jobs, and one package per CPU is
    /// installed at once: that takes far less memory than a build.
    #[must_use]
    pub fn from_config() -> Self {
        let cpus =
            || std::thread::available_parallelism().map_or(1, usize::from);
        let set = zoi_core::config::read_config()
            .ok()
            .and_then(|config| config.jobs)
            .map(|jobs| if jobs == 0 { cpus() } else { jobs });
        let jobs = set.unwrap_or(3);
        Self {
            downloads: crate::util::download_jobs().max(1),
            jobs,
            installs: set.unwrap_or_else(|| cpus().clamp(jobs, 16))
        }
    }
}

/// Where a package is in the pipeline.
enum Status<P> {
    /// Not started.
    Pending,
    /// Being downloaded, verified or built.
    Preparing,
    /// Ready to install, holding what preparing produced.
    Prepared(P),
    /// Being installed.
    Installing,
    /// Installed.
    Installed,
    /// Failed to prepare or install.
    Failed
}

/// The pipeline's shared state.
struct State<P> {
    /// Each task's status, in task order.
    status: Vec<Status<P>>,
    /// Tasks being prepared or installed right now.
    active: usize,
    /// Whether installing may start (see [`Gate`]).
    gate_open: bool,
    /// Each task's dependencies that are tasks too, as indices.
    deps: Vec<Vec<usize>>,
    /// How much work waits for each task, its own included.
    urgency: Vec<u64>,
    /// What failed; the first failure stops the pipeline.
    failures: Vec<Failure>
}

/// What a worker does next.
enum Work<P> {
    /// Prepare the task at this index.
    Prepare(usize),
    /// Install the task at this index with what preparing produced.
    Install(usize, P),
    /// Prepare and install a [`Lane::Caller`] task on the calling thread.
    PrepareAndInstall(usize),
    /// Wait for another worker to finish something.
    Wait,
    /// Stop: everything is done, the pipeline failed, or nothing is left
    /// for this kind of worker.
    Exit
}

/// The kinds of worker threads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Worker {
    /// Prepares [`Lane::Download`] tasks.
    Download,
    /// Installs, and prepares [`Lane::Jobs`] tasks.
    Jobs,
    /// Only installs.
    Install,
    /// The calling thread: a jobs worker that also runs [`Lane::Caller`]
    /// tasks.
    Caller
}

/// The tasks, which do not change.
struct Plan<'t> {
    /// The tasks.
    tasks: &'t [Task],
    /// Their indices, by id.
    index_of: HashMap<&'t str, usize>
}

impl Plan<'_> {
    /// The lane of the task at `index`.
    fn lane(&self, index: usize) -> Option<Lane> {
        self.tasks.get(index).map(|task| task.lane)
    }

    /// The id of the task at `index`.
    fn id(&self, index: usize) -> &str {
        self.tasks.get(index).map_or("", |task| task.id.as_str())
    }

    /// The indices of the tasks among `ids`.
    fn indices<'i>(
        &self,
        ids: impl IntoIterator<Item = &'i String>
    ) -> Vec<usize> {
        ids.into_iter()
            .filter_map(|id| self.index_of.get(id.as_str()).copied())
            .collect()
    }

    /// For each task, how much there is to install one after the other from
    /// it on, along the longest way through the tasks that wait for it.
    fn urgency(&self, deps: &[Vec<usize>]) -> Vec<u64> {
        let mut dependents = vec![Vec::new(); deps.len()];
        // How many tasks that wait for it have no result yet.
        let mut open = vec![0_usize; deps.len()];
        for (index, deps) in deps.iter().enumerate() {
            for dep in deps {
                if let Some(of) = dependents.get_mut(*dep) {
                    of.push(index);
                }
            }
        }
        for (open, dependents) in open.iter_mut().zip(&dependents) {
            *open = dependents.len();
        }
        let mut urgency: Vec<u64> = vec![0; deps.len()];
        let mut ready: Vec<usize> = (0..deps.len())
            .filter(|index| open.get(*index) == Some(&0))
            .collect();
        while let Some(index) = ready.pop() {
            let after = dependents
                .get(index)
                .into_iter()
                .flatten()
                .filter_map(|dependent| urgency.get(*dependent).copied())
                .max()
                .unwrap_or(0);
            // Each package takes some time, however small it is.
            let own = self.tasks.get(index).map_or(0, |task| task.size);
            if let Some(slot) = urgency.get_mut(index) {
                *slot = after.saturating_add(own).saturating_add(1 << 20);
            }
            for dep in deps.get(index).into_iter().flatten() {
                if let Some(open) = open.get_mut(*dep) {
                    *open -= 1;
                    if *open == 0 {
                        ready.push(*dep);
                    }
                }
            }
        }
        urgency
    }

    /// Whether every dependency of the task at `index` is installed.
    fn deps_installed<P>(state: &State<P>, index: usize) -> bool {
        state.deps.get(index).is_none_or(|deps| {
            deps.iter().all(|dep| {
                matches!(state.status.get(*dep), Some(Status::Installed))
            })
        })
    }

    /// The first pending task in `lane`.
    fn pending_in<P>(&self, state: &State<P>, lane: Lane) -> Option<usize> {
        (0..state.status.len()).find(|&index| {
            matches!(state.status.get(index), Some(Status::Pending))
                && self.lane(index) == Some(lane)
        })
    }

    /// The prepared task whose dependencies are installed and that most work
    /// waits for; the first of several.
    fn ready_to_install<P>(state: &State<P>) -> Option<usize> {
        if !state.gate_open {
            return None;
        }
        (0..state.status.len())
            .filter(|&index| {
                matches!(state.status.get(index), Some(Status::Prepared(_)))
                    && Self::deps_installed(state, index)
            })
            .max_by_key(|&index| {
                (state.urgency.get(index).copied(), std::cmp::Reverse(index))
            })
    }

    /// The first [`Lane::Caller`] task whose dependencies are installed.
    fn ready_on_caller<P>(&self, state: &State<P>) -> Option<usize> {
        if !state.gate_open {
            return None;
        }
        (0..state.status.len()).find(|&index| {
            matches!(state.status.get(index), Some(Status::Pending))
                && self.lane(index) == Some(Lane::Caller)
                && Self::deps_installed(state, index)
        })
    }

    /// Whether every task is installed.
    fn all_installed<P>(state: &State<P>) -> bool {
        state
            .status
            .iter()
            .all(|status| matches!(status, Status::Installed))
    }

    /// Picks what `worker` does next, marking the task it takes.
    fn next_work<P>(&self, state: &mut State<P>, worker: Worker) -> Work<P> {
        if !state.failures.is_empty() || Self::all_installed(state) {
            return Work::Exit;
        }
        if worker == Worker::Download {
            return match self.pending_in(state, Lane::Download) {
                Some(index) => start(state, index, Work::Prepare(index)),
                None => Work::Exit
            };
        }
        if let Some(index) = Self::ready_to_install(state)
            && let Some(slot) = state.status.get_mut(index)
            && let Status::Prepared(prepared) =
                std::mem::replace(slot, Status::Installing)
        {
            state.active += 1;
            return Work::Install(index, prepared);
        }
        if worker == Worker::Caller
            && let Some(index) = self.ready_on_caller(state)
        {
            return start(state, index, Work::PrepareAndInstall(index));
        }
        let pending = self.pending_in(state, Lane::Jobs);
        if worker != Worker::Install
            && let Some(index) = pending
        {
            return start(state, index, Work::Prepare(index));
        }
        if state.active == 0
            && pending.is_none()
            && self.pending_in(state, Lane::Download).is_none()
            && self.ready_on_caller(state).is_none()
        {
            // Nothing runs and nothing can start: the remaining packages
            // wait on each other.
            let stuck: Vec<&str> = state
                .status
                .iter()
                .enumerate()
                .filter(|(_, status)| !matches!(status, Status::Installed))
                .map(|(index, _)| self.id(index))
                .collect();
            state.failures.push(Failure {
                id: None,
                error: anyhow!(
                    "these packages wait on each other and cannot be \
                     installed in any order: {}",
                    stuck.join(", ")
                )
            });
            return Work::Exit;
        }
        Work::Wait
    }
}

/// Marks the task at `index` as started and returns `work`.
fn start<P>(state: &mut State<P>, index: usize, work: Work<P>) -> Work<P> {
    if let Some(slot) = state.status.get_mut(index) {
        *slot = match work {
            Work::Prepare(_) => Status::Preparing,
            _ => Status::Installing
        };
    }
    state.active += 1;
    work
}

/// Runs `step`, turning a panic in it into an error: the other threads wait
/// for the step to end, and would wait forever.
fn caught<T>(step: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    catch_unwind(AssertUnwindSafe(step)).unwrap_or_else(|panic| {
        let reason = panic
            .downcast_ref::<&str>()
            .map(ToString::to_string)
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown reason".to_string());
        Err(anyhow!("Zoi crashed while working on it: {reason}"))
    })
}

/// Runs the pipeline over `tasks` and returns how many packages it
/// installed, or every failure.
///
/// - `prepare` downloads and verifies (or builds) a package, on the thread its
///   [`Lane`] says.
/// - `verify` runs once, over every prepared package, before the first install
///   with [`Gate::VerifyFirst`] (never with [`Gate::Overlap`]). The packages it
///   returns are installed after those named there, not after all of their
///   [`Task::deps`].
/// - `install` installs a prepared package once its dependencies are installed,
///   on a `jobs` thread (on the calling thread for [`Lane::Caller`]).
///
/// The first failure stops the pipeline: nothing new starts, what runs
/// finishes, and every failure is returned.
///
/// # Errors
///
/// Returns the failures when a package fails to prepare or install, the
/// verification fails, or the dependencies cannot be ordered (a cycle).
pub fn run<P, Prep, Verify, Install>(
    tasks: &[Task],
    gate: Gate,
    workers: Workers,
    prepare: Prep,
    verify: Verify,
    install: Install
) -> Result<usize, Vec<Failure>>
where
    P: Send,
    Prep: Fn(&str) -> anyhow::Result<P> + Sync,
    Verify: Fn(&[(&str, &P)]) -> anyhow::Result<Order> + Sync,
    Install: Fn(&str, P) -> anyhow::Result<()> + Sync
{
    let plan = Plan {
        tasks,
        index_of: tasks
            .iter()
            .enumerate()
            .map(|(index, task)| (task.id.as_str(), index))
            .collect()
    };
    let deps: Vec<Vec<usize>> =
        tasks.iter().map(|task| plan.indices(&task.deps)).collect();
    let state = Mutex::new(State {
        status: tasks.iter().map(|_| Status::Pending).collect(),
        active: 0,
        gate_open: gate != Gate::VerifyFirst,
        urgency: plan.urgency(&deps),
        deps,
        failures: Vec::new()
    });
    let changed = Condvar::new();
    {
        let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        open_gate_when_prepared(&plan, &mut guard, &verify);
    }

    let run_worker = |worker: Worker| {
        loop {
            let work = {
                let mut guard =
                    state.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if stop_requested()
                        && guard.failures.is_empty()
                        && !Plan::all_installed(&guard)
                    {
                        guard.failures.push(Failure {
                            id: None,
                            error: Code::Cancelled.mark(anyhow!("interrupted"))
                        });
                        changed.notify_all();
                    }
                    match plan.next_work(&mut guard, worker) {
                        Work::Wait => {
                            guard = changed
                                .wait(guard)
                                .unwrap_or_else(PoisonError::into_inner);
                        }
                        work => break work
                    }
                }
            };
            let (index, outcome) = match work {
                Work::Exit | Work::Wait => break,
                Work::Prepare(index) => {
                    let outcome = caught(|| prepare(plan.id(index)));
                    let mut guard =
                        state.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.active -= 1;
                    match outcome {
                        Ok(prepared) => {
                            if let Some(slot) = guard.status.get_mut(index) {
                                *slot = Status::Prepared(prepared);
                            }
                            open_gate_when_prepared(&plan, &mut guard, &verify);
                        }
                        Err(error) => fail(&plan, &mut guard, index, error)
                    }
                    drop(guard);
                    changed.notify_all();
                    continue;
                }
                Work::Install(index, prepared) => {
                    if gate != Gate::PrepareOnly {
                        note_install_started();
                    }
                    (index, caught(|| install(plan.id(index), prepared)))
                }
                Work::PrepareAndInstall(index) => {
                    note_install_started();
                    let id = plan.id(index);
                    (index, caught(|| prepare(id).and_then(|p| install(id, p))))
                }
            };
            let mut guard =
                state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.active -= 1;
            match outcome {
                Ok(()) => {
                    if let Some(slot) = guard.status.get_mut(index) {
                        *slot = Status::Installed;
                    }
                }
                Err(error) => fail(&plan, &mut guard, index, error)
            }
            drop(guard);
            changed.notify_all();
        }
    };

    let downloads = tasks
        .iter()
        .filter(|task| task.lane == Lane::Download)
        .count()
        .min(workers.downloads.max(1));
    std::thread::scope(|scope| {
        for _ in 0..downloads {
            scope.spawn(|| run_worker(Worker::Download));
        }
        for _ in 1..workers.jobs.max(1) {
            scope.spawn(|| run_worker(Worker::Jobs));
        }
        for _ in workers.jobs.max(1)..workers.installs.min(tasks.len()) {
            scope.spawn(|| run_worker(Worker::Install));
        }
        run_worker(Worker::Caller);
    });

    let state = state.into_inner().unwrap_or_else(PoisonError::into_inner);
    if state.failures.is_empty() {
        Ok(state
            .status
            .iter()
            .filter(|status| matches!(status, Status::Installed))
            .count())
    } else {
        Err(state.failures)
    }
}

/// Records that the task at `index` failed, which stops the pipeline.
fn fail<P>(
    plan: &Plan<'_>,
    state: &mut State<P>,
    index: usize,
    error: anyhow::Error
) {
    if let Some(slot) = state.status.get_mut(index) {
        *slot = Status::Failed;
    }
    state.failures.push(Failure {
        id: Some(plan.id(index).to_string()),
        error
    });
}

/// With [`Gate::VerifyFirst`], opens the gate once every package outside
/// [`Lane::Caller`] is prepared and `verify` passed over them.
fn open_gate_when_prepared<P, Verify>(
    plan: &Plan<'_>,
    state: &mut State<P>,
    verify: &Verify
) where
    Verify: Fn(&[(&str, &P)]) -> anyhow::Result<Order>
{
    if state.gate_open || !state.failures.is_empty() {
        return;
    }
    let mut prepared = Vec::new();
    for (index, status) in state.status.iter().enumerate() {
        match status {
            Status::Prepared(p) => prepared.push((plan.id(index), p)),
            _ if plan.lane(index) == Some(Lane::Caller) => {}
            _ => return
        }
    }
    match caught(|| verify(&prepared)) {
        Ok(order) => {
            for (id, after) in &order {
                if let Some(index) = plan.index_of.get(id.as_str())
                    && let Some(deps) = state.deps.get_mut(*index)
                {
                    *deps = plan.indices(after);
                }
            }
            if !order.is_empty() {
                state.urgency = plan.urgency(&state.deps);
            }
            state.gate_open = true;
        }
        Err(error) => state.failures.push(Failure { id: None, error })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use super::*;

    /// A task in `lane` depending on `deps`.
    fn task(id: &str, deps: &[&str], lane: Lane) -> Task {
        Task {
            id: id.to_string(),
            deps: deps.iter().map(ToString::to_string).collect(),
            lane,
            size: 0
        }
    }

    /// Two download threads and two jobs threads.
    const WORKERS: Workers = Workers {
        downloads: 2,
        jobs: 2,
        installs: 3
    };

    /// A package whose install panics fails like any other; the others do
    /// not wait for it forever.
    #[test]
    fn a_panic_is_a_failure() {
        let tasks = [
            task("a", &[], Lane::Download),
            task("b", &["a"], Lane::Download)
        ];
        let failures = run(
            &tasks,
            Gate::Overlap,
            WORKERS,
            |id| Ok(id.to_string()),
            |_| Ok(Order::new()),
            |id, _| {
                assert_ne!(id, "a", "broken package");
                Ok(())
            }
        )
        .expect_err("a panicked");
        assert_eq!(failures.len(), 1);
        let failure = failures.first().expect("one failure");
        assert_eq!(failure.id.as_deref(), Some("a"));
        assert!(failure.error.to_string().contains("broken package"));
    }

    /// Runs `tasks` with a prepare step that sleeps `delay(id)` and logs
    /// `prepared <id>` / `installed <id>`; `fail_on` fails that step.
    fn run_logged(
        tasks: &[Task],
        gate: Gate,
        delay: impl Fn(&str) -> u64 + Sync,
        fail_on: Option<&str>
    ) -> (Result<usize, Vec<Failure>>, Vec<String>) {
        let log = Mutex::new(Vec::new());
        let push = |entry: String| {
            log.lock().expect("log").push(entry);
        };
        let result = run(
            tasks,
            gate,
            WORKERS,
            |id| {
                std::thread::sleep(Duration::from_millis(delay(id)));
                if fail_on == Some(format!("prepare {id}").as_str()) {
                    return Err(anyhow!("download of {id} failed"));
                }
                push(format!("prepared {id}"));
                Ok(id.to_string())
            },
            |prepared| {
                push(format!("verified {}", prepared.len()));
                Ok(Order::new())
            },
            |id, prepared| {
                assert_eq!(id, prepared);
                if fail_on == Some(format!("install {id}").as_str()) {
                    return Err(anyhow!("install of {id} failed"));
                }
                push(format!("installed {id}"));
                Ok(())
            }
        );
        (result, log.into_inner().expect("log"))
    }

    /// Where `entry` is in `log`.
    fn at(log: &[String], entry: &str) -> usize {
        log.iter()
            .position(|e| e == entry)
            .unwrap_or_else(|| panic!("{entry} missing from {log:?}"))
    }

    #[test]
    fn installs_follow_dependencies() {
        let tasks = [
            task("app", &["lib", "tool"], Lane::Download),
            task("lib", &["base"], Lane::Download),
            task("tool", &[], Lane::Jobs),
            task("base", &[], Lane::Download)
        ];
        let (result, log) = run_logged(&tasks, Gate::Overlap, |_| 5, None);
        assert_eq!(result.expect("pipeline"), 4);
        assert!(at(&log, "installed base") < at(&log, "installed lib"));
        assert!(at(&log, "installed lib") < at(&log, "installed app"));
        assert!(at(&log, "installed tool") < at(&log, "installed app"));
        assert!(!log.iter().any(|e| e.starts_with("verified")));
    }

    #[test]
    fn overlap_installs_while_others_download() {
        let tasks = [
            task("fast", &[], Lane::Download),
            task("slow", &[], Lane::Download)
        ];
        let (result, log) = run_logged(
            &tasks,
            Gate::Overlap,
            |id| if id == "slow" { 300 } else { 1 },
            None
        );
        assert_eq!(result.expect("pipeline"), 2);
        assert!(at(&log, "installed fast") < at(&log, "prepared slow"));
    }

    #[test]
    fn verify_first_prepares_everything_before_installing() {
        let tasks = [
            task("fast", &[], Lane::Download),
            task("slow", &["fast"], Lane::Download),
            task("built", &[], Lane::Jobs)
        ];
        let (result, log) = run_logged(
            &tasks,
            Gate::VerifyFirst,
            |id| if id == "slow" { 100 } else { 1 },
            None
        );
        assert_eq!(result.expect("pipeline"), 3);
        let verified = at(&log, "verified 3");
        let first_install = log
            .iter()
            .position(|e| e.starts_with("installed"))
            .expect("an install");
        assert!(at(&log, "prepared slow") < verified);
        assert!(verified < first_install);
        assert!(at(&log, "installed fast") < at(&log, "installed slow"));
    }

    #[test]
    fn failed_verification_installs_nothing() {
        let tasks = [task("a", &[], Lane::Download)];
        let result: Result<usize, Vec<Failure>> = run(
            &tasks,
            Gate::VerifyFirst,
            WORKERS,
            |_| Ok(()),
            |_| Err(anyhow!("built against newer libraries")),
            |_, ()| panic!("nothing may install")
        );
        let failures = result.expect_err("verification fails");
        assert!(failures.iter().all(|f| f.id.is_none()));
    }

    #[test]
    fn a_failed_download_stops_dependents() {
        let tasks = [
            task("dep", &[], Lane::Download),
            task("app", &["dep"], Lane::Download)
        ];
        let (result, log) =
            run_logged(&tasks, Gate::Overlap, |_| 1, Some("prepare dep"));
        let failures = result.expect_err("dep fails");
        assert!(failures.iter().any(|f| f.id.as_deref() == Some("dep")));
        assert!(!log.contains(&"installed app".to_string()));
    }

    #[test]
    fn a_failed_install_stops_further_installs() {
        let tasks = [
            task("a", &[], Lane::Jobs),
            task("b", &["a"], Lane::Jobs),
            task("c", &["b"], Lane::Jobs)
        ];
        let (result, log) =
            run_logged(&tasks, Gate::Overlap, |_| 1, Some("install b"));
        assert!(result.is_err());
        assert!(log.contains(&"installed a".to_string()));
        assert!(!log.contains(&"installed c".to_string()));
    }

    #[test]
    fn a_cycle_is_reported_instead_of_hanging() {
        let tasks = [
            task("a", &["b"], Lane::Download),
            task("b", &["a"], Lane::Download)
        ];
        let (result, _) = run_logged(&tasks, Gate::Overlap, |_| 1, None);
        let failures = result.expect_err("cycle");
        assert!(failures.iter().any(|f| f.id.is_none()));
    }

    #[test]
    fn caller_lane_runs_on_the_calling_thread_after_its_deps() {
        let caller = std::thread::current().id();
        let tasks = [
            task("dep", &[], Lane::Download),
            task("built", &["dep"], Lane::Caller)
        ];
        let installed = Mutex::new(Vec::new());
        let result = run(
            &tasks,
            Gate::VerifyFirst,
            WORKERS,
            |id| {
                if id == "built" {
                    assert_eq!(std::thread::current().id(), caller);
                }
                Ok(())
            },
            |_| Ok(Order::new()),
            |id, ()| {
                installed.lock().expect("log").push(id.to_string());
                Ok(())
            }
        );
        assert_eq!(result.expect("pipeline"), 2);
        assert_eq!(
            installed.into_inner().expect("log"),
            vec!["dep".to_string(), "built".to_string()]
        );
    }

    /// What the check says about the order replaces what the tasks say.
    #[test]
    fn the_check_can_let_a_package_go_first() {
        let tasks = [
            task("base", &[], Lane::Download),
            task("free", &["base"], Lane::Download),
            task("after", &["base"], Lane::Download)
        ];
        let log = Mutex::new(Vec::new());
        let result = run(
            &tasks,
            Gate::VerifyFirst,
            WORKERS,
            |_| Ok(()),
            |_| Ok(Order::from([("free".to_string(), BTreeSet::new())])),
            |id, ()| {
                if id == "base" {
                    // It ends once the one that does not wait is there.
                    while !log
                        .lock()
                        .expect("log")
                        .contains(&"free".to_string())
                    {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                log.lock().expect("log").push(id.to_string());
                Ok(())
            }
        );
        assert_eq!(result.expect("pipeline"), 3);
        assert_eq!(log.into_inner().expect("log"), ["free", "base", "after"]);
    }

    /// The one is installed first that the longest chain waits for.
    #[test]
    fn the_longest_chain_goes_first() {
        let mut tasks = [
            task("a-alone", &[], Lane::Jobs),
            task("base", &[], Lane::Jobs),
            task("middle", &["base"], Lane::Jobs),
            task("top", &["middle"], Lane::Jobs),
            task("z-large", &[], Lane::Jobs)
        ];
        if let Some(large) = tasks.last_mut() {
            large.size = 100 << 20;
        }
        let log = Mutex::new(Vec::new());
        let result = run(
            &tasks,
            Gate::VerifyFirst,
            Workers {
                downloads: 1,
                jobs: 1,
                installs: 1
            },
            |_| Ok(()),
            |_| Ok(Order::new()),
            |id, ()| {
                log.lock().expect("log").push(id.to_string());
                Ok(())
            }
        );
        assert_eq!(result.expect("pipeline"), 5);
        assert_eq!(
            log.into_inner().expect("log"),
            ["z-large", "base", "middle", "a-alone", "top"]
        );
    }

    #[test]
    fn ids_outside_the_pipeline_order_nothing() {
        let tasks = [task("app", &["already-installed"], Lane::Jobs)];
        let (result, _) = run_logged(&tasks, Gate::Overlap, |_| 1, None);
        assert_eq!(result.expect("pipeline"), 1);
    }

    #[test]
    fn nothing_to_do_is_done() {
        let (result, _) = run_logged(&[], Gate::VerifyFirst, |_| 1, None);
        assert_eq!(result.expect("pipeline"), 0);
    }
}
