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

use crate::{
    protocol::{Action, Operation, Profile},
    provision::{self, Plan},
    registry::{Environment, Registry},
    store::{Root, read_json, write_json},
};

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
                        package
                            .matches_workspace_identity(tool, self.inputs.get("package-lock.json"))
                    })
        })
    }
}

struct State {
    jobs: BTreeMap<u64, Job>,
    active: Option<(u64, Arc<AtomicBool>)>,
    stop: bool,
}

pub(crate) struct Manager {
    root: Root,
    identity: Value,
    state: Mutex<State>,
}

impl Manager {
    pub fn open(root: Root) -> Result<Arc<Self>> {
        let dir = root.path().join("jobs");
        fs::create_dir_all(&dir)?;
        let mut jobs = BTreeMap::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.path().extension().is_none_or(|ext| ext != "json") {
                continue;
            }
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
                let registry = self.registry()?;
                let state = self.state.lock().unwrap();
                Ok(json!({"pid": std::process::id(), "root": self.root.path(),
                        "config_path": self.root.path().join("config.json"), "service": self.identity,
                        "client_matches_service": true,
                        "managed_path": registry.managed_path(), "development_path": registry.stores()[1], "testing_path": registry.stores()[2],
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
            } => {
                if development_root.is_some() || testing_root.is_some() {
                    let state = self.state.lock().unwrap();
                    ensure!(
                        !state.stop
                            && state.active.is_none()
                            && state.jobs.values().all(|job| !job.phase.active()),
                        "Wait for the provisioning queue to finish before selecting storage"
                    );
                    let mut config: crate::registry::Config =
                        read_json(&self.root.path().join("config.json"))?.unwrap_or_default();
                    if let Some(path) = development_root {
                        config.development_root =
                            Some(crate::store::display_path(&Root::local_path(&path)?).into());
                    }
                    if let Some(path) = testing_root {
                        config.testing_root =
                            Some(crate::store::display_path(&Root::local_path(&path)?).into());
                    }
                    if let Some(testing) = &config.testing_root {
                        let retained = testing.join(".cirnet-toolchains/storage.json");
                        if !retained.exists() {
                            write_json(
                                &retained,
                                &json!({"schema":1,"testing_root": crate::store::display_path(testing),"existing_root":config.existing_root.as_deref().map(crate::store::display_path)}),
                            )?;
                        }
                    }
                    write_json(&self.root.path().join("config.json"), &config)?;
                }
                let registry = self.registry()?;
                Ok(
                    json!({"state":self.root.path(),"development":registry.stores()[1],"testing":registry.stores()[2],"legacy":registry.stores()[0]}),
                )
            }
            Action::Workspace {
                root,
                repositories,
                preview,
                offline,
            } => Ok(workspace_report(&self.registry()?, &root, &repositories, preview, offline)?.0),
            Action::WorkspaceSubmit {
                root,
                repositories,
                preview,
                offline,
            } => self.submit_workspace(&root, &repositories, &preview, offline),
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
                Ok(json!(
                    state.jobs.values().rev().take(50).collect::<Vec<_>>()
                ))
            }
            Action::Job { id } => {
                let state = self.state.lock().unwrap();
                let job = state.jobs.get(&id).context("Unknown job ID")?;
                let mut value = serde_json::to_value(job)?;
                if matches!(job.phase, Phase::Succeeded | Phase::Blocked) {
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
                let mut job = state.jobs.get(&id).cloned().context("Unknown job ID")?;
                match job.phase {
                    Phase::Queued => job.phase = Phase::Cancelled,
                    Phase::Running => job.phase = Phase::Cancelling,
                    Phase::Cancelling | Phase::Cancelled => return Ok(json!(job)),
                    _ => anyhow::bail!("Job has already completed"),
                }
                self.replace(&mut state, &mut job)?;
                if let Some((active, stop)) = &state.active
                    && *active == id
                {
                    stop.store(true, Ordering::Release);
                }
                Ok(json!(job))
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
        let registry = self.registry()?;
        let (mut report, mut plans) =
            workspace_report(&registry, root, repositories, true, offline)?;
        ensure!(
            report["fingerprint"] == expected,
            "Workspace preview changed. Review a fresh preview."
        );
        let mut state = self.state.lock().unwrap();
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
                jobs.push(json!({"repository": repository, "id": job.id, "phase": job.phase}));
                continue;
            }
            let mut review = WorkspaceReview::from_plan(&registry, &plan);
            review.workspace_fingerprint = expected.to_owned();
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
                Ok(job) => {
                    jobs.push(json!({"repository": repository, "id": job.id, "phase": job.phase}))
                }
                Err(error) => {
                    jobs.push(json!({"repository": repository, "error": format!("{error:#}")}))
                }
            }
        }
        drop(state);
        if jobs.iter().any(|job| job["id"].is_u64()) {
            self.start_worker();
        }
        report["jobs"] = json!(jobs);
        Ok(report)
    }

    fn replace(&self, state: &mut State, job: &mut Job) -> Result<()> {
        job.updated_at_ms = now();
        write_json(
            &self
                .root
                .path()
                .join("jobs")
                .join(format!("{}.json", job.id)),
            job,
        )?;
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
                if state.active.is_some() {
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
                    eprintln!("Cannot start job {}: {error:#}", job.id);
                    return;
                }
                let stop = Arc::new(AtomicBool::new(false));
                state.active = Some((job.id, Arc::clone(&stop)));
                (job, stop)
            };
            let result = self.run(&job, &stop);
            let mut state = self.state.lock().unwrap();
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
                eprintln!("Cannot record job {}: {error:#}", job.id);
                state.stop = true;
            }
            state.active = None;
            if state.stop {
                return;
            }
        }
    }

    fn run(&self, job: &Job, stop: &AtomicBool) -> Result<(Environment, BTreeMap<String, String>)> {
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
                self.replace(&mut state, &mut latest)
            },
        )
    }
}

pub fn preview_request(request: crate::protocol::Request) -> crate::protocol::Reply {
    use crate::protocol::{Reply, VERSION};
    if request.version != VERSION {
        return Reply::failure(
            "unsupported_version",
            format!("Use protocol version {VERSION}"),
        );
    }
    let result = (|| {
        ensure!(
            !crate::pipe::current_token_is_elevated()?,
            "Run Toolchains previews with a standard user token"
        );
        let registry = Registry::open(Root::existing()?)?;
        match request.action {
            Action::Workspace {
                root,
                repositories,
                preview,
                offline,
            } => Ok(workspace_report(&registry, &root, &repositories, preview, offline)?.0),
            Action::Preview {
                profile,
                operation,
                offline,
            } => Ok(serde_json::to_value(provision::preview(
                &registry, &profile, operation, offline,
            )?)?),
            _ => anyhow::bail!(
                "Only workspace discovery and provisioning previews are supported locally"
            ),
        }
    })();
    match result {
        Ok(value) => Reply::success(value),
        Err(error) => Reply::failure("preview_failed", format!("{error:#}")),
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
            let tools = match Registry::workspace_tools(&repository) {
                Ok(tools) => tools,
                Err(error) => {
                    entry["error"] = format!("{error:#}").into();
                    return entry;
                }
            };
            entry["additional_tools"] = json!(tools);
            if preview {
                let profile = Profile {
                    repository,
                    revision: None,
                    verification: false,
                    additional_tools: tools,
                };
                match provision::preview(registry, &profile, Operation::Setup, offline) {
                    Ok(plan) => {
                        if plan.environment.repository_id.as_deref() != Some(&id) {
                            entry["error"] = "Repository identity changed during discovery".into();
                            return entry;
                        }
                        entry["ready"] = plan.environment.missing.is_empty().into();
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
                            let lockfile = Registry::web_package(&step.tool)
                                .and_then(|_| plan.environment.inputs.get("package-lock.json"));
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
                    Err(error) => entry["error"] = format!("{error:#}").into(),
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
    ))?);
    let ready = preview
        && !entries.is_empty()
        && entries.iter().all(|entry| entry["ready"] == true)
        && !discovery_blocked;
    Ok((
        json!({"repositories": entries, "fingerprint": fingerprint, "skipped": skipped,
        "tool_groups": groups.into_values().collect::<Vec<_>>(), "ready": ready}),
        plans,
    ))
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
