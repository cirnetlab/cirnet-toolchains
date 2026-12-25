use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    protocol::{
        Action, MAX_FRAME, Operation, Profile, Reply, Request, VERSION, WorkspacePage,
        WorkspaceSection,
    },
    transport,
};
#[cfg(target_os = "linux")]
use crate::provisioning::linux_worker;
use crate::{
    provisioning::provision::{self, Plan},
    resolution::registry::{
        Config, Environment, NoToolRequirements, Registry, UnsupportedRequirements,
    },
    store::{Root, read_json, write_json},
};

#[derive(Debug)]
pub(crate) struct WorkspacePreviewChanged;

impl std::fmt::Display for WorkspacePreviewChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Workspace preview changed. Review a fresh preview.")
    }
}

impl std::error::Error for WorkspacePreviewChanged {}

pub(crate) fn preview_failure(code: &'static str, error: anyhow::Error) -> Reply {
    let code = if error.is::<WorkspacePreviewChanged>() {
        "workspace_preview_changed"
    } else {
        code
    };
    Reply::failure(code, format!("{error:#}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Queued,
    Running,
    Cancelling,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
    Blocked,
}

impl Phase {
    fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::Cancelling)
    }
}

impl Job {
    fn report(&self) -> Result<Value> {
        let mut result = serde_json::to_value(self)?;
        if let Some(fields) = result.as_object_mut() {
            fields.remove("workspace_review");
            if let Some(review) = &self.workspace_review {
                fields.insert(
                    "workspace_fingerprint".into(),
                    json!(review.workspace_fingerprint),
                );
            }
        }
        Ok(result)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    id: u64,
    profile: Profile,
    operation: Operation,
    preview: String,
    offline: bool,
    allow_installer: bool,
    phase: Phase,
    created_at_ms: u64,
    updated_at_ms: u64,
    completed_steps: usize,
    total_steps: usize,
    error: Option<String>,
    environment_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_review: Option<WorkspaceReview>,
}

#[derive(Clone, Serialize, Deserialize)]
struct WorkspaceReview {
    inputs: BTreeMap<String, String>,
    repository_id: Option<String>,
    steps: Value,
    tools: Value,
    stores: [PathBuf; 3],
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    shared_packages: BTreeMap<String, Vec<provision::Package>>,
    #[serde(default)]
    workspace_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_summary: Option<Value>,
}

impl WorkspaceReview {
    fn from_plan(registry: &Registry, plan: &Plan) -> Self {
        Self {
            inputs: plan.environment.inputs.clone(),
            repository_id: plan.environment.repository_id.clone(),
            steps: json!(plan.steps),
            tools: json!(plan.environment.tools),
            stores: registry.stores().map(std::path::Path::to_owned),
            shared_packages: BTreeMap::new(),
            workspace_fingerprint: String::new(),
            workspace_summary: None,
        }
    }

    fn check(&self, registry: &Registry, plan: &Plan) -> Result<()> {
        let old = self.steps.as_array().context("Invalid reviewed steps")?;
        let tools = self
            .tools
            .as_array()
            .context("Invalid reviewed tool identities")?;
        let current = Self::from_plan(registry, plan);
        let steps = current.steps.as_array().context("Invalid current steps")?;
        let current_tools = current
            .tools
            .as_array()
            .context("Invalid current tool identities")?;
        ensure!(
            current.stores == self.stores
                && current.inputs == self.inputs
                && current.repository_id == self.repository_id
                && tools.iter().all(|tool| current_tools.contains(tool))
                && old.len() == steps.len()
                && old.iter().zip(steps).all(|(before, after)| {
                    before == after
                        || after["disposition"] == "reuse"
                            && before["tool"] == after["tool"]
                            && before["requirement"] == after["requirement"]
                            && (before["package"].is_null()
                                || self.reuses_reviewed_package(plan, before, after))
                }),
            "Workspace requirements or selected tools changed. Review a fresh preview."
        );
        Ok(())
    }

    fn reuses_reviewed_package(&self, plan: &Plan, before: &Value, after: &Value) -> bool {
        let selected = serde_json::from_value::<provision::Package>(before["package"].clone()).ok();
        plan.environment.tools.iter().any(|tool| {
            after["tool"] == tool.tool
                && self
                    .shared_packages
                    .get(&tool.tool)
                    .into_iter()
                    .flatten()
                    .chain(selected.iter())
                    .any(|package| {
                        package.matches_workspace_identity(
                            tool,
                            Registry::web_lock(&self.inputs, &tool.tool),
                        )
                    })
        })
    }
}

struct State {
    jobs: BTreeMap<u64, Job>,
    active: Option<(u64, Arc<AtomicBool>)>,
    stop: bool,
    journal_error: Option<String>,
}

pub(crate) struct Manager {
    root: Root,
    identity: Value,
    state: Mutex<State>,
}

impl Manager {
    pub fn open(root: Root) -> Result<Arc<Self>> {
        #[cfg(target_os = "linux")]
        let _provider = linux_worker::recovery_lock(&root)?;
        let dir = root.path().join("jobs");
        fs::create_dir_all(&dir)?;
        ensure!(dir.canonicalize()? == dir, "Job journal must not redirect");
        let mut jobs = BTreeMap::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.path().extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            ensure!(
                entry.file_type()?.is_file(),
                "Job journal entry must be a regular file: {}",
                entry.path().display()
            );
            let Some(mut job) = read_json::<Job>(&entry.path())? else {
                continue;
            };
            ensure!(
                entry.file_name() == format!("{}.json", job.id).as_str(),
                "Job ID/file mismatch"
            );
            if job.phase.active() {
                job.phase = Phase::Interrupted;
                job.error = Some(
                    "Service stopped before this job completed. Review a fresh preview to recover."
                        .into(),
                );
                job.updated_at_ms = now();
                write_json(&entry.path(), &job)?;
            }
            jobs.insert(job.id, job);
        }
        let executable = std::env::current_exe()?;
        let mut identity = crate::client_identity();
        identity["sha256"] = crate::store::file_digest(&executable)?.into();
        identity["executable"] = json!(executable);
        Ok(Arc::new(Self {
            root,
            identity,
            state: Mutex::new(State {
                jobs,
                active: None,
                stop: false,
                journal_error: None,
            }),
        }))
    }

    pub fn idle(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.active.is_none() && state.jobs.values().all(|job| !job.phase.active())
    }

    pub fn stopping(&self) -> bool {
        self.state.lock().unwrap().stop
    }

    pub fn dispatch(self: &Arc<Self>, action: Action) -> Result<Value> {
        match action {
            Action::Status {} => {
                let registry = self.registry();
                let state = self.state.lock().unwrap();
                Ok(json!({"pid": std::process::id(), "root": self.root.path(),
                        "config_path": self.root.path().join("config.json"), "service": self.identity,
                        "client_matches_service": true,
                        "managed_path": registry.as_ref().ok().map(Registry::managed_path),
                        "development_path": registry.as_ref().ok().map(|r| r.stores()[1]), "testing_path": registry.as_ref().ok().map(|r| r.stores()[2]),
                        "storage_error": registry.err().map(|error| format!("{error:#}")), "journal_error": state.journal_error,
                        "active_jobs": state.jobs.values().filter(|j| j.phase.active()).count(), "stopping": state.stop}))
            }
            Action::Stop {} => {
                let mut state = self.state.lock().unwrap();
                ensure!(
                    state.active.is_none() && state.jobs.values().all(|job| !job.phase.active()),
                    "Jobs are active. Wait for completion or cancel them before stopping."
                );
                state.stop = true;
                Ok(json!({"stopping": true}))
            }
            Action::Profiles {} => Ok(json!(Registry::profiles())),
            Action::TierInventory { tier } => Ok(self.registry()?.tier_inventory(tier)),
            Action::Storage {
                development_root,
                testing_root,
            } => self.configure_storage(development_root, testing_root, None, None),
            Action::ConfigureStorage {
                development_root,
                testing_root,
                managed_root,
                existing_root,
            } => {
                self.configure_storage(development_root, testing_root, managed_root, existing_root)
            }
            Action::Workspace {
                root,
                repositories,
                preview,
                offline,
                page,
            } => workspace_page(
                workspace_report(
                    &Registry::for_workspace(self.root.clone())?,
                    &root,
                    &repositories,
                    preview,
                    offline,
                )?
                .0,
                page,
            ),
            Action::WorkspaceSubmit {
                root,
                repositories,
                preview,
                offline,
            } => self.submit_workspace(&root, &repositories, &preview, offline),
            Action::WorkspaceJobs { fingerprint, after } => {
                self.workspace_jobs(&fingerprint, after)
            }
            Action::Inventory { repository: None } => {
                Ok(serde_json::to_value(self.registry()?.inventory())?)
            }
            Action::Inventory {
                repository: Some(repository),
            } => Ok(serde_json::to_value(
                self.registry()?.resolve(&repository)?,
            )?),
            Action::Resolve {
                repository,
                revision,
                verification,
                additional_tools,
            } => Ok(serde_json::to_value(self.registry()?.resolve_with(
                &repository,
                revision.as_deref(),
                verification,
                &additional_tools,
            )?)?),
            Action::Preview {
                profile,
                operation,
                offline,
            } => Ok(serde_json::to_value(provision::preview(
                &self.registry()?,
                &profile,
                operation,
                offline,
            )?)?),
            Action::Submit {
                profile,
                operation,
                preview,
                offline,
                allow_installer,
            } => self.submit(profile, operation, preview, offline, allow_installer),
            Action::Jobs {} => {
                let state = self.state.lock().unwrap();
                Ok(Value::Array(
                    state
                        .jobs
                        .values()
                        .rev()
                        .take(50)
                        .map(Job::report)
                        .collect::<Result<Vec<_>>>()?,
                ))
            }
            Action::Job { id } => {
                let state = self.state.lock().unwrap();
                let job = state.jobs.get(&id).context("Unknown job ID")?;
                let mut value = job.report()?;
                if matches!(job.phase, Phase::Succeeded | Phase::Blocked)
                    && job.environment_fingerprint.is_some()
                {
                    value["environment_lock"] = json!(
                        self.root
                            .path()
                            .join("environments")
                            .join(format!("{id}.json"))
                    );
                }
                Ok(value)
            }
            Action::Logs { id } => {
                ensure!(
                    self.state.lock().unwrap().jobs.contains_key(&id),
                    "Unknown job ID"
                );
                let mut bytes = Vec::new();
                if let Ok(file) = File::open(self.log_path(id)) {
                    file.take(256 * 1024).read_to_end(&mut bytes)?;
                }
                Ok(
                    json!({"id": id, "content": String::from_utf8_lossy(&bytes), "truncated": bytes.len() == 256 * 1024}),
                )
            }
            Action::Cancel { id } => {
                let mut state = self.state.lock().unwrap();
                state.check_journal()?;
                let mut job = state.jobs.get(&id).cloned().context("Unknown job ID")?;
                match job.phase {
                    Phase::Queued => job.phase = Phase::Cancelled,
                    Phase::Running => job.phase = Phase::Cancelling,
                    Phase::Cancelling | Phase::Cancelled => return job.report(),
                    _ => anyhow::bail!("Job has already completed"),
                }
                if let Some((active, stop)) = &state.active
                    && *active == id
                {
                    stop.store(true, Ordering::Release);
                }
                if let Err(error) = self.replace(&mut state, &mut job) {
                    state.interrupt_jobs(&error);
                    return Err(error.context("Cannot record cancellation in the job journal"));
                }
                job.report()
            }
            Action::Recover {
                id,
                preview,
                allow_installer,
            } => {
                let job = self
                    .state
                    .lock()
                    .unwrap()
                    .jobs
                    .get(&id)
                    .cloned()
                    .context("Unknown job ID")?;
                ensure!(
                    matches!(
                        job.phase,
                        Phase::Interrupted | Phase::Failed | Phase::Cancelled | Phase::Blocked
                    ),
                    "Only interrupted, failed, blocked or cancelled jobs can be recovered"
                );
                self.submit(
                    job.profile,
                    job.operation,
                    preview,
                    job.offline,
                    allow_installer,
                )
            }
        }
    }

    fn configure_storage(
        &self,
        development: Option<PathBuf>,
        testing: Option<PathBuf>,
        managed: Option<PathBuf>,
        existing: Option<PathBuf>,
    ) -> Result<Value> {
        if development.is_some() || testing.is_some() || managed.is_some() || existing.is_some() {
            let state = self.state.lock().unwrap();
            state.check_journal()?;
            ensure!(
                !state.stop
                    && state.active.is_none()
                    && state.jobs.values().all(|job| !job.phase.active()),
                "Wait for the provisioning queue to finish before selecting storage"
            );
            let config_path = self.root.path().join("config.json");
            let mut config: Config = read_json(&config_path)?.unwrap_or_default();
            let changed_testing = testing
                .as_deref()
                .map(Registry::storage_directory)
                .transpose()?;
            for (setting, value) in [
                (&mut config.development_root, development),
                (&mut config.testing_root, testing),
                (&mut config.managed_root, managed),
                (&mut config.existing_root, existing),
            ] {
                if let Some(path) = value {
                    *setting = Some(
                        crate::store::display_path(&Registry::storage_directory(&path)?).into(),
                    );
                }
            }
            let retained = changed_testing
                .as_ref()
                .map(|path| Registry::platform_store(path).join("storage.json"));
            let marker: Option<Value> = retained.as_deref().map(read_json).transpose()?.flatten();
            if let Some(marker) = &marker {
                ensure!(
                    marker["schema"] == 1 && marker["testing_root"].is_string(),
                    "Invalid retained testing storage record"
                );
            }
            // Rebase inherited paths only when the retained record identifies which root moved.
            if let (Some(path), Some(old)) = (
                &changed_testing,
                marker.as_ref().and_then(|m| m["testing_root"].as_str()),
            ) {
                for setting in [&mut config.managed_root, &mut config.existing_root] {
                    if setting.as_deref() == Some(std::path::Path::new(old))
                        && Registry::storage_directory(std::path::Path::new(old)).is_err()
                    {
                        *setting = Some(crate::store::display_path(path).into());
                    }
                }
            }
            let proposed = Registry::with_config(self.root.clone(), config)?;
            if let (Some(path), Some(retained)) = (changed_testing, retained) {
                let folder = Root::at(&Registry::platform_store(&path))?;
                ensure!(
                    folder.path() == Registry::platform_store(&path),
                    "Managed tool storage must not redirect"
                );
                write_json(
                    &retained,
                    &json!({
                        "schema": 1,
                        "testing_root": crate::store::display_path(&path),
                        "previous_testing_root": marker.as_ref().and_then(|old| {
                            let location = crate::store::display_path(&path);
                            old["testing_root"].as_str().filter(|old| *old != location)
                                .or_else(|| old["previous_testing_root"].as_str())
                        }),
                        "existing_root": proposed.config.existing_root
                    }),
                )?;
            }
            // Store only owner configuration. Bundled package defaults are loaded on demand.
            let mut config: Config = read_json(&config_path)?.unwrap_or_default();
            config.development_root = proposed.config.development_root.clone();
            config.testing_root = proposed.config.testing_root.clone();
            config.managed_root = proposed.config.managed_root.clone();
            config.existing_root = proposed.config.existing_root.clone();
            write_json(&config_path, &config)?;
        }
        let registry = self.registry()?;
        Ok(
            json!({"state":self.root.path(),"development":registry.stores()[1],"testing":registry.stores()[2],"legacy":registry.stores()[0]}),
        )
    }
    fn registry(&self) -> Result<Registry> {
        Registry::open(self.root.clone())
    }

    fn submit(
        self: &Arc<Self>,
        profile: Profile,
        operation: Operation,
        preview: String,
        offline: bool,
        allow_installer: bool,
    ) -> Result<Value> {
        let repository = profile
            .repository
            .canonicalize()
            .context("Open job repository")?;
        let matching = |state: &State| {
            state
                .jobs
                .values()
                .find(|job| {
                    matches!(job.phase, Phase::Queued | Phase::Running)
                        && job.profile.repository == repository
                        && job.operation == operation
                        && job.preview == preview
                        && job.offline == offline
                        && job.allow_installer == allow_installer
                })
                .cloned()
        };
        if let Some(job) = matching(&self.state.lock().unwrap()) {
            return Ok(json!(job));
        }
        let computed = provision::preview(&self.registry()?, &profile, operation, offline);
        let mut state = self.state.lock().unwrap();
        state.check_journal()?;
        if let Some(job) = matching(&state) {
            return Ok(json!(job));
        }
        let plan = computed?;
        check_plan(&plan, &preview)?;
        ensure!(!state.stop, "Service is stopping");
        ensure!(
            state.jobs.values().filter(|job| job.phase.active()).count() < 16,
            "Job queue is full"
        );
        let job = self.enqueue(&mut state, profile, &plan, allow_installer, None)?;
        drop(state);
        self.start_worker();
        Ok(json!(job))
    }

    fn enqueue(
        &self,
        state: &mut State,
        profile: Profile,
        plan: &Plan,
        allow_installer: bool,
        workspace_review: Option<WorkspaceReview>,
    ) -> Result<Job> {
        let id = state.jobs.last_key_value().map_or(1, |(id, _)| id + 1);
        let mut job = Job {
            id,
            profile: Profile {
                repository: plan.environment.repository.clone(),
                ..profile
            },
            operation: plan.operation,
            preview: plan.fingerprint.clone(),
            offline: plan.offline,
            allow_installer,
            phase: Phase::Queued,
            created_at_ms: now(),
            updated_at_ms: now(),
            completed_steps: 0,
            total_steps: plan.steps.len(),
            error: None,
            environment_fingerprint: None,
            pending: BTreeMap::new(),
            workspace_review,
        };
        self.replace(state, &mut job)?;
        Ok(job)
    }

    fn start_worker(self: &Arc<Self>) {
        let manager = Arc::clone(self);
        std::thread::spawn(move || manager.drain());
    }

    fn submit_workspace(
        self: &Arc<Self>,
        root: &std::path::Path,
        repositories: &[PathBuf],
        expected: &str,
        offline: bool,
    ) -> Result<Value> {
        let registry = Registry::for_workspace(self.root.clone())?;
        let (report, mut plans) = workspace_report(&registry, root, repositories, true, offline)?;
        if report["fingerprint"] != expected {
            return Err(WorkspacePreviewChanged.into());
        }
        let mut state = self.state.lock().unwrap();
        let summary = workspace_counts(&report);
        state.check_journal()?;
        ensure!(!state.stop, "Service is stopping");
        ensure!(
            state.jobs.values().filter(|job| job.phase.active()).count() + plans.len() <= 512,
            "Workspace job queue is full"
        );
        let mut packages = BTreeMap::<_, BTreeMap<_, _>>::new();
        for step in plans.iter().flat_map(|(_, plan)| &plan.steps) {
            if let Some(package) = &step.package
                && package.workspace_shareable()
            {
                packages
                    .entry(step.tool.clone())
                    .or_default()
                    .entry(package.version.clone())
                    .or_insert_with(|| package.clone());
            }
        }
        // Apply exact pins first so later compatible jobs can reuse their packages.
        plans.sort_by_key(|(_, plan)| {
            (
                plan.steps.iter().any(|step| step.package.is_some()),
                std::cmp::Reverse(
                    plan.steps
                        .iter()
                        .filter(|step| step.package.is_some() && step.requirement.exact.is_some())
                        .count(),
                ),
            )
        });
        let mut jobs = Vec::new();
        let mut failed_to_queue = 0;
        let mut enqueue_error = None;
        for (profile, plan) in plans {
            let repository = profile.repository.clone();
            let existing = state.jobs.values().find(|job| {
                job.phase.active()
                    && job
                        .workspace_review
                        .as_ref()
                        .is_some_and(|review| review.workspace_fingerprint == expected)
                    && job.profile.repository == repository
                    && job.preview == plan.fingerprint
            });
            if let Some(job) = existing {
                jobs.push(json!({"id": job.id, "phase": job.phase}));
                continue;
            }
            let mut review = WorkspaceReview::from_plan(&registry, &plan);
            review.workspace_fingerprint = expected.to_owned();
            review.workspace_summary = Some(summary.clone());
            for step in &plan.steps {
                if let Some(candidates) = packages.get(&step.tool) {
                    let compatible: Vec<_> = candidates
                        .values()
                        .filter(|package| step.requirement.accepts(&package.version))
                        .cloned()
                        .collect();
                    if !compatible.is_empty() {
                        review.shared_packages.insert(step.tool.clone(), compatible);
                    }
                }
            }
            match self.enqueue(&mut state, profile, &plan, false, Some(review)) {
                Ok(job) => jobs.push(json!({"id": job.id, "phase": job.phase})),
                Err(error) => {
                    failed_to_queue += 1;
                    enqueue_error.get_or_insert_with(|| {
                        format!("{error:#}").chars().take(1024).collect::<String>()
                    });
                }
            }
        }
        drop(state);
        if jobs.iter().any(|job| job["id"].is_u64()) {
            self.start_worker();
        }
        Ok(json!({
            "fingerprint": expected,
            "jobs": jobs,
            "summary": summary,
            "ready": false,
            "failed_to_queue": failed_to_queue,
            "enqueue_error": enqueue_error,
        }))
    }

    fn workspace_jobs(&self, fingerprint: &str, after: u64) -> Result<Value> {
        ensure!(
            fingerprint.len() == 64
                && fingerprint
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "Select a workspace preview fingerprint"
        );
        let state = self.state.lock().unwrap();
        let belongs = |job: &Job| {
            job.workspace_review
                .as_ref()
                .is_some_and(|review| review.workspace_fingerprint == fingerprint)
        };
        let mut latest = BTreeMap::new();
        for job in state.jobs.values().filter(|job| belongs(job)) {
            latest.insert(&job.profile.repository, job);
        }
        let outcome = latest
            .values()
            .max_by_key(|job| job.id)
            .and_then(|job| job.workspace_review.as_ref()?.workspace_summary.as_ref())
            .map(|summary| workspace_outcome(summary, latest.values().map(|job| job.phase)));
        let mut matching = state
            .jobs
            .range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded))
            .map(|(_, job)| job)
            .filter(|job| belongs(job));
        let jobs: Vec<_> = matching
            .by_ref()
            .take(128)
            .map(|job| json!({"id": job.id, "phase": job.phase}))
            .collect();
        let next = matching
            .next()
            .and_then(|_| jobs.last())
            .map(|job| &job["id"]);
        Ok(
            json!({"fingerprint": fingerprint, "jobs": jobs, "next_after": next, "outcome": outcome}),
        )
    }

    fn replace(&self, state: &mut State, job: &mut Job) -> Result<()> {
        job.updated_at_ms = now();
        let journal = self.root.path().join("jobs");
        ensure!(
            journal.canonicalize()? == journal,
            "Job journal must not redirect"
        );
        write_json(&journal.join(format!("{}.json", job.id)), job)?;
        state.jobs.insert(job.id, job.clone());
        Ok(())
    }

    fn log_path(&self, id: u64) -> PathBuf {
        self.root.path().join("jobs").join(format!("{id}.log"))
    }

    fn drain(&self) {
        loop {
            let (mut job, stop) = {
                let mut state = self.state.lock().unwrap();
                if state.stop || state.journal_error.is_some() || state.active.is_some() {
                    return;
                }
                let Some(mut job) = state
                    .jobs
                    .values()
                    .find(|job| job.phase == Phase::Queued)
                    .cloned()
                else {
                    return;
                };
                job.phase = Phase::Running;
                if let Err(error) = self.replace(&mut state, &mut job) {
                    state.interrupt_jobs(&error);
                    return;
                }
                let stop = Arc::new(AtomicBool::new(false));
                state.active = Some((job.id, Arc::clone(&stop)));
                (job, stop)
            };
            let result = self.run(&job, &stop);
            let mut state = self.state.lock().unwrap();
            if state.journal_error.is_some() {
                state.active = None;
                return;
            }
            job = state.jobs[&job.id].clone();
            let result = result.and_then(|(environment, pending)| {
                provision::checkpoint(&stop)?;
                write_json(
                    &self
                        .root
                        .path()
                        .join("environments")
                        .join(format!("{}.json", job.id)),
                    &environment,
                )?;
                Ok((environment, pending))
            });
            match result {
                Ok((environment, pending)) => {
                    job.phase = if pending.is_empty() {
                        Phase::Succeeded
                    } else {
                        Phase::Blocked
                    };
                    job.environment_fingerprint = Some(environment.fingerprint);
                    job.pending = pending;
                    job.error = None;
                }
                Err(error) => {
                    job.phase = if stop.load(Ordering::Acquire) {
                        Phase::Cancelled
                    } else {
                        Phase::Failed
                    };
                    job.error = Some(format!("{error:#}"));
                    if let Ok(mut log) = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(self.log_path(job.id))
                    {
                        let _ = writeln!(log, "{error:#}");
                    }
                }
            }
            if let Err(error) = self.replace(&mut state, &mut job) {
                state.interrupt_jobs(&error);
            }
            state.active = None;
            if state.stop {
                return;
            }
        }
    }

    fn run(
        &self,
        job: &Job,
        stop: &Arc<AtomicBool>,
    ) -> Result<(Environment, BTreeMap<String, String>)> {
        #[cfg(all(any(windows, target_os = "linux"), not(test)))]
        let _probe_cancellation = crate::store::ProbeCancellation::bind(Arc::clone(stop));
        let registry = self.registry()?;
        if job.workspace_review.is_some() {
            ensure!(
                job.profile.repository.canonicalize()? == job.profile.repository,
                "Workspace checkout moved or redirects. Review a fresh preview."
            );
        }
        let _install_lock = if job.operation == Operation::Verify {
            None
        } else {
            Some(registry.lock_managed()?)
        };
        #[cfg(target_os = "linux")]
        let _install_lock = _install_lock
            .map(|mut locks| {
                locks.push(linux_worker::recovery_lock(&self.root)?);
                Ok::<_, anyhow::Error>(locks)
            })
            .transpose()?;
        #[cfg(target_os = "linux")]
        let _worker_locks =
            linux_worker::InstallLocks::borrow(_install_lock.as_deref().unwrap_or_default());
        let plan = provision::preview(&registry, &job.profile, job.operation, job.offline)?;
        if let Some(review) = &job.workspace_review {
            ensure!(
                plan.environment.repository == job.profile.repository,
                "Workspace checkout moved or redirects. Review a fresh preview."
            );
            review.check(&registry, &plan)?;
        } else {
            check_plan(&plan, &job.preview)?;
        }
        let mut log = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(self.log_path(job.id))?;
        provision::execute(
            &self.root,
            &registry,
            &plan,
            job.allow_installer,
            stop,
            &mut log,
            |completed, total| {
                let mut state = self.state.lock().unwrap();
                let mut latest = state.jobs[&job.id].clone();
                latest.completed_steps = completed;
                latest.total_steps = total;
                state.check_journal()?;
                if let Err(error) = self.replace(&mut state, &mut latest) {
                    state.interrupt_jobs(&error);
                    return Err(error.context("Cannot record progress in the job journal"));
                }
                Ok(())
            },
        )
    }
}

impl State {
    fn check_journal(&self) -> Result<()> {
        if let Some(error) = &self.journal_error {
            anyhow::bail!("{error}");
        }
        Ok(())
    }

    fn interrupt_jobs(&mut self, error: &anyhow::Error) {
        let detail = format!(
            "Cannot update the job journal: {error:#}. Restore access and restart Toolchains before recovering jobs."
        );
        eprintln!("{detail}");
        self.journal_error = Some(detail.clone());
        if let Some((_, stop)) = &self.active {
            stop.store(true, Ordering::Release);
        }
        for job in self.jobs.values_mut().filter(|job| job.phase.active()) {
            job.phase = Phase::Interrupted;
            job.updated_at_ms = now();
            job.error = Some(detail.clone());
        }
    }
}

pub fn preview_request(request: Request) -> Reply {
    if request.version != VERSION {
        return Reply::failure(
            "unsupported_version",
            format!("Use protocol version {VERSION}"),
        );
    }
    let result = (|| {
        ensure!(
            !transport::current_token_is_elevated()?,
            "Run Toolchains previews with a standard user token"
        );
        let state_root = Root::existing()?;
        match request.action {
            Action::Workspace {
                root,
                repositories,
                preview,
                offline,
                page,
            } => workspace_page(
                workspace_report(
                    &Registry::for_workspace(state_root)?,
                    &root,
                    &repositories,
                    preview,
                    offline,
                )?
                .0,
                page,
            ),
            Action::Preview {
                profile,
                operation,
                offline,
            } => Ok(serde_json::to_value(provision::preview(
                &Registry::open(state_root)?,
                &profile,
                operation,
                offline,
            )?)?),
            _ => anyhow::bail!(
                "Only workspace discovery and provisioning previews are supported locally"
            ),
        }
    })();
    match result {
        Ok(value) => Reply::success(value),
        Err(error) => preview_failure("preview_failed", error),
    }
}

fn workspace_report(
    registry: &Registry,
    root: &std::path::Path,
    repositories: &[PathBuf],
    preview: bool,
    offline: bool,
) -> Result<(Value, Vec<(Profile, Plan)>)> {
    let discovery = registry.workspace(root, repositories)?;
    let mut plans = Vec::new();
    let mut groups = BTreeMap::<String, Value>::new();
    let entries: Vec<_> = discovery
        .repositories
        .into_iter()
        .map(|(repository, id)| {
            let mut entry = json!({"repository": repository, "repository_id": id});
            entry["additional_tools"] = json!([]);
            if preview {
                let profile = Profile {
                    repository,
                    revision: None,
                    verification: false,
                    additional_tools: Vec::new(),
                };
                match provision::preview(registry, &profile, Operation::Setup, offline) {
                    Ok(plan) => {
                        if plan.environment.repository_id.as_deref() != Some(&id) {
                            entry["error"] = "Repository identity changed during discovery".into();
                            entry["status"] = "failed".into();
                            return entry;
                        }
                        entry["ready"] = plan.environment.missing.is_empty().into();
                        entry["status"] = json!(if plan.steps.is_empty() {
                            "no_tools"
                        } else if plan.environment.missing.is_empty() {
                            "ready"
                        } else if plan
                            .steps
                            .iter()
                            .any(|step| step.requires_approval || step.owner_action.is_some())
                        {
                            "blocked"
                        } else {
                            "pending"
                        });
                        for step in &plan.steps {
                            let installed = plan
                                .environment
                                .tools
                                .iter()
                                .find(|tool| tool.tool == step.tool);
                            let version = step
                                .package
                                .as_ref()
                                .map(|package| package.version.as_str())
                                .or_else(|| installed.map(|tool| tool.version.as_str()));
                            let Some(version) = version else {
                                continue;
                            };
                            let lockfile = Registry::web_package(&step.tool).and_then(|_| {
                                Registry::web_lock(&plan.environment.inputs, &step.tool)
                            });
                            let key =
                                json!([step.tool, version, step.package, installed, lockfile])
                                    .to_string();
                            let group = groups.entry(key).or_insert_with(|| json!({
                                "tool": step.tool, "version": version, "action": step.disposition,
                                "package_lock_sha256": lockfile, "repositories": []
                            }));
                            group["repositories"]
                                .as_array_mut()
                                .unwrap()
                                .push(json!(profile.repository));
                        }
                        entry["preview"] = json!(plan);
                        plans.push((profile, plan));
                    }
                    Err(error) if error.is::<NoToolRequirements>() => {
                        entry["status"] = "unconfigured".into();
                        entry["unconfigured"] = format!("{error:#}").into();
                        if !repositories.is_empty() {
                            entry["error"] = entry["unconfigured"].clone();
                        }
                    }
                    Err(error) => {
                        if error.is::<UnsupportedRequirements>() {
                            entry["unsupported"] = true.into();
                            entry["status"] = "unsupported".into();
                        } else {
                            entry["status"] = "failed".into();
                        }
                        entry["error"] = format!("{error:#}").into();
                    }
                }
            }
            entry
        })
        .collect();
    let discovery_blocked = discovery
        .skipped
        .values()
        .any(|diagnostic| diagnostic.blocked);
    let skipped: Vec<_> = discovery
        .skipped
        .into_iter()
        .map(|(repository, issue)| json!({"repository": repository, "reason": issue.reason, "blocked": issue.blocked}))
        .collect();
    let fingerprint = crate::store::digest(&serde_json::to_vec(&(
        root.canonicalize()?,
        repositories,
        offline,
        &entries,
        &skipped,
        registry.stores(),
    ))?);
    let ready = preview
        && !entries.is_empty()
        && entries.iter().all(|entry| entry["ready"] == true)
        && !discovery_blocked;
    let mut report = json!({"repositories": entries, "fingerprint": fingerprint, "skipped": skipped, "stores": registry.stores(),
        "tool_groups": groups.into_values().collect::<Vec<_>>(), "ready": ready});
    report["summary"] = workspace_counts(&report);
    Ok((report, plans))
}

fn workspace_counts(report: &Value) -> Value {
    let repositories = report["repositories"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let skipped = report["skipped"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let groups = report["tool_groups"]
        .as_array()
        .map(Vec::len)
        .unwrap_or_default();
    json!({
        "repositories": repositories.len(),
        "repository_errors": repositories.iter().filter(|entry| entry.get("error").is_some()).count(),
        "ready_repositories": repositories.iter().filter(|entry| entry["ready"] == true).count(),
        "blocked_repositories": repositories.iter().filter(|entry| entry["status"] == "blocked").count(),
        "pending_repositories": repositories.iter().filter(|entry| entry["status"] == "pending").count(),
        "failed_repositories": repositories.iter().filter(|entry| entry["status"] == "failed").count(),
        "planned_repositories": repositories.iter().filter(|entry| entry.get("preview").is_some()).count(),
        "no_tools_repositories": repositories.iter().filter(|entry| entry["preview"]["steps"].as_array().is_some_and(Vec::is_empty)).count(),
        "unsupported_repositories": repositories.iter().filter(|entry| entry["unsupported"] == true).count(),
        "unconfigured_repositories": repositories.iter().filter(|entry| entry.get("unconfigured").is_some()).count(),
        "skipped": skipped.len(),
        "blocked_discovery": skipped.iter().filter(|entry| entry["blocked"] == true).count(),
        "tool_groups": groups,
    })
}

fn workspace_outcome(summary: &Value, phases: impl IntoIterator<Item = Phase>) -> Value {
    let mut result = summary.clone();
    let mut ready = 0;
    let mut pending = 0;
    let mut blocked = 0;
    let mut failed = 0;
    for phase in phases {
        match phase {
            Phase::Succeeded => ready += 1,
            Phase::Blocked => blocked += 1,
            phase if phase.active() => pending += 1,
            _ => failed += 1,
        }
    }
    let planned = summary["planned_repositories"].as_u64().unwrap_or_default();
    result["ready_repositories"] = json!(ready);
    result["pending_repositories"] = json!(pending);
    result["blocked_repositories"] = json!(blocked);
    result["failed_repositories"] =
        json!(failed + summary["failed_repositories"].as_u64().unwrap_or_default());
    result["not_queued_repositories"] =
        json!(planned.saturating_sub(ready + pending + blocked + failed));
    let provisioning_succeeded = ready > 0
        && ready == planned
        && summary["repository_errors"] == 0
        && summary["blocked_discovery"] == 0;
    result["provisioning_succeeded"] = json!(provisioning_succeeded);
    result["ready"] = json!(provisioning_succeeded && summary["unconfigured_repositories"] == 0);
    result
}

fn workspace_page(mut report: Value, page: Option<WorkspacePage>) -> Result<Value> {
    // Leave space for the protocol envelope and the page metadata.
    const PAGE_BYTES: usize = MAX_FRAME - 4096;
    let summary = workspace_counts(&report);
    if page.is_none() && serde_json::to_vec(&report)?.len() <= PAGE_BYTES {
        return Ok(report);
    }
    let page = page.unwrap_or(WorkspacePage {
        section: WorkspaceSection::Repositories,
        offset: 0,
        fingerprint: None,
    });
    ensure!(
        page.offset == 0 || page.fingerprint.is_some(),
        "Supply the workspace fingerprint when requesting a continuation page"
    );
    if page
        .fingerprint
        .is_some_and(|fingerprint| report["fingerprint"] != fingerprint)
    {
        return Err(WorkspacePreviewChanged.into());
    }
    let field = page.section.field();
    let Value::Array(records) = report[field].take() else {
        anyhow::bail!("Workspace section is unavailable");
    };
    ensure!(
        page.offset <= records.len(),
        "Workspace page offset exceeds the section size"
    );
    let total = records.len();
    let mut items = Vec::new();
    let mut bytes = 0;
    for record in records.into_iter().skip(page.offset) {
        let size = serde_json::to_vec(&record)?.len() + 1;
        ensure!(
            size <= PAGE_BYTES || !items.is_empty(),
            "A workspace entry exceeds the IPC limit. Select a narrower workspace or inspect the repository directly."
        );
        if bytes + size > PAGE_BYTES {
            break;
        }
        bytes += size;
        items.push(record);
    }
    let end = page.offset + items.len();
    let mut result = json!({
        "fingerprint": report["fingerprint"],
        "ready": report["ready"],
        "stores": report["stores"],
        "summary": summary,
        "page": {"section": field, "offset": page.offset, "total": total, "next_offset": (end < total).then_some(end)},
    });
    result[field] = Value::Array(items);
    Ok(result)
}

fn check_plan(plan: &Plan, expected: &str) -> Result<()> {
    ensure!(
        plan.fingerprint == expected,
        "Preview changed. Review a fresh preview before submitting."
    );
    Ok(())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod workspace_tests {
    use super::*;

    #[test]
    fn queued_job_journal_write_failure_is_terminal_in_memory() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = Root::at(fixture.path())?;
        let manager = Manager::open(root.clone())?;
        let repo = root.path().join("project");
        fs::create_dir(&repo)?;
        fs::write(
            repo.join("cirnet-toolchain.json"),
            r#"{"schema":1,"tools":{}}"#,
        )?;
        let profile = Profile {
            repository: repo,
            revision: None,
            verification: false,
            additional_tools: vec![],
        };
        let plan = provision::preview(&manager.registry()?, &profile, Operation::Setup, true)?;
        let job = manager.enqueue(
            &mut manager.state.lock().unwrap(),
            profile,
            &plan,
            false,
            None,
        )?;
        let journal = root.path().join("jobs/1.json");
        let backup = root.path().join("jobs/1.saved");
        fs::rename(&journal, &backup)?;
        fs::create_dir(&journal)?;
        manager.drain();
        let status = manager.dispatch(Action::Job { id: job.id })?;
        assert_eq!(status["phase"], "interrupted");
        assert!(status["error"].as_str().unwrap().contains("journal"));
        assert!(manager.idle());
        fs::remove_dir(&journal)?;
        fs::rename(backup, journal)?;
        let recovered = Manager::open(root)?;
        assert_eq!(
            recovered.dispatch(Action::Job { id: job.id })?["phase"],
            "interrupted"
        );
        Ok(())
    }

    #[test]
    fn large_preview_pages_fit_the_pipe_and_preserve_details() -> Result<()> {
        let entries: Vec<_> = (0..80)
            .map(|id| json!({"repository_id": id, "preview": "é\n".repeat(7000)}))
            .collect();
        let report = json!({
            "fingerprint": "reviewed", "ready": false,
            "repositories": entries, "skipped": [{"reason": "bad origin"}], "tool_groups": []
        });
        assert!(serde_json::to_vec(&report)?.len() > MAX_FRAME);
        let mut offset = 0;
        loop {
            let result = workspace_page(
                report.clone(),
                (offset != 0).then(|| WorkspacePage {
                    section: WorkspaceSection::Repositories,
                    offset,
                    fingerprint: Some("reviewed".into()),
                }),
            )?;
            assert_eq!(result["summary"]["skipped"], 1);
            let items = result["repositories"].as_array().unwrap();
            assert_eq!(items, &entries[offset..offset + items.len()]);
            offset += items.len();
            let next = result["page"]["next_offset"].as_u64();
            assert!(serde_json::to_vec(&Reply::success(result))?.len() <= MAX_FRAME);
            match next {
                Some(next) => assert_eq!(next as usize, offset),
                None => break,
            }
        }
        assert_eq!(offset, entries.len());
        let page = WorkspacePage {
            section: WorkspaceSection::Skipped,
            offset: 0,
            fingerprint: Some("old".into()),
        };
        assert!(workspace_page(report, Some(page)).is_err());
        Ok(())
    }
}
#[test]
fn workspace_readiness_requires_every_configured_checkout_and_no_unconfigured_checkout() {
    let mut summary = json!({
        "planned_repositories": 2, "repository_errors": 0, "blocked_discovery": 0,
        "unconfigured_repositories": 1, "skipped": 1,
    });
    let configured = workspace_outcome(&summary, [Phase::Succeeded, Phase::Succeeded]);
    assert_eq!(configured["provisioning_succeeded"], true);
    assert_eq!(configured["ready"], false);
    summary["unconfigured_repositories"] = 0.into();
    let partial = workspace_outcome(&summary, [Phase::Succeeded, Phase::Blocked]);
    assert_eq!(partial["provisioning_succeeded"], false);
    assert_eq!(partial["ready"], false);
    assert_eq!(partial["ready_repositories"], 1);
    assert_eq!(partial["blocked_repositories"], 1);
    let incomplete = workspace_outcome(&summary, [Phase::Succeeded]);
    assert_eq!(incomplete["provisioning_succeeded"], false);
    assert_eq!(incomplete["not_queued_repositories"], 1);
    assert_eq!(
        workspace_outcome(&summary, [Phase::Succeeded, Phase::Succeeded])["ready"],
        true
    );
    for phase in [Phase::Failed, Phase::Cancelled, Phase::Running] {
        let outcome = workspace_outcome(&summary, [Phase::Succeeded, phase]);
        assert_eq!(outcome["provisioning_succeeded"], false);
    }
    for field in ["repository_errors", "blocked_discovery"] {
        summary[field] = 1.into();
        let outcome = workspace_outcome(&summary, [Phase::Succeeded, Phase::Succeeded]);
        assert_eq!(outcome["provisioning_succeeded"], false);
        summary[field] = 0.into();
    }
}
