//! Mining a node's chains: a process of its own, and a client of the node.
use crate::node::Target;
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use lattice_mining::{
    Coordinator, CoordinatorOptions, CpuWorker, Cycle, HttpNodeClient, ProcessWorker, Worker,
    template_request,
};
use lattice_node::config::{FILE_NAME, RETIRED_MINING_KEY, write_durably};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Write,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

pub const SETTINGS_FILE: &str = "miner.json";
/// For the node to build a template.
const TEMPLATE_TIMEOUT: u64 = 60;

/// The miner's own settings. A misspelt recipient would burn every reward,
/// so a key it does not know is refused.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct MinerConfig {
    pub worker: Option<String>,
    pub workers: Option<usize>,
    pub batch_size: Option<u64>,
    pub recipients: BTreeMap<String, String>,
    pub min_work: BTreeMap<String, String>,
    pub min_block_interval_seconds: Option<u64>,
    pub template_timeout_seconds: Option<u64>,
    pub round_deadline_multiplier: Option<u32>,
}
pub struct Options {
    pub target: Target,
    /// Instead of the root's.
    pub config: Option<PathBuf>,
}
impl Options {
    fn root(&self) -> &std::path::Path {
        &self.target.layout.root
    }
    /// The settings; those an older `lattice.json` holds are copied to the
    /// miner's file, which is read from then on.
    fn load(&self) -> Result<MinerConfig> {
        let own = self.root().join(SETTINGS_FILE);
        let file = self.config.as_ref().unwrap_or(&own);
        if self.config.is_none()
            && !own.try_exists()?
            && let Some(mut mine) = retired(self.root())
        {
            mine.as_object_mut().and_then(|mine| mine.remove("enabled"));
            let config: MinerConfig = serde_json::from_value(mine.clone())
                .with_context(|| format!("{RETIRED_MINING_KEY} in {FILE_NAME}"))?;
            write_durably(&own, &serde_json::to_vec_pretty(&mine)?)?;
            eprintln!(
                "copied {RETIRED_MINING_KEY} in {FILE_NAME} to {}, which the miner reads from now on",
                own.display()
            );
            return Ok(config);
        }
        let bytes = std::fs::read(file).with_context(|| {
            format!(
                "no miner settings in {}: write its recipients there",
                file.display()
            )
        })?;
        serde_json::from_slice(&bytes).with_context(|| file.display().to_string())
    }
}
fn retired(root: &std::path::Path) -> Option<Value> {
    let bytes = std::fs::read(root.join(FILE_NAME)).ok()?;
    let mut settings: Value = serde_json::from_slice(&bytes).ok()?;
    let mine = settings.get_mut(RETIRED_MINING_KEY)?.take();
    mine.is_object().then_some(mine)
}
/// Whether this root has a miner.
pub fn configured(root: &std::path::Path) -> bool {
    root.join(SETTINGS_FILE).exists() || retired(root).is_some()
}

/// The settings checked, and where the node is now.
#[derive(PartialEq)]
struct Settings {
    mine: MinerConfig,
    request: Value,
    worker: Option<PathBuf>,
    node: String,
    credential: PathBuf,
}
impl Settings {
    fn read(options: &Options) -> Result<Self> {
        let mine = options.load()?;
        ensure!(
            mine.workers.is_none_or(|n| (1..=1024).contains(&n)),
            "workers is 1 to 1024"
        );
        ensure!(mine.batch_size != Some(0), "batchSize is at least 1");
        ensure!(
            mine.template_timeout_seconds
                .is_none_or(|n| (1..=TEMPLATE_TIMEOUT).contains(&n)),
            "templateTimeoutSeconds is 1 to {TEMPLATE_TIMEOUT}"
        );
        ensure!(
            mine.round_deadline_multiplier != Some(0),
            "roundDeadlineMultiplier is at least 1"
        );
        for (chain, address) in &mine.recipients {
            ensure!(
                lattice_sdk::primitives::standard_cid(address),
                "the recipient for {chain} is not an address"
            );
        }
        let entries = |map: &BTreeMap<String, String>| {
            map.iter()
                .map(|(chain, value)| format!("{chain}={value}"))
                .collect::<Vec<_>>()
        };
        let request = template_request(&entries(&mine.recipients), &entries(&mine.min_work))?;
        let worker = match mine.worker.as_deref() {
            None | Some("cpu") => None,
            Some(path) => {
                let path = options.root().join(path);
                ensure!(path.is_file(), "no worker at {}", path.display());
                Some(path)
            }
        };
        let rpc = options.target.rpc()?;
        Ok(Self {
            mine,
            request,
            worker,
            node: rpc.url().into(),
            credential: rpc.credential().into(),
        })
    }
    fn coordinator(&self) -> Result<Coordinator> {
        let timeout = self
            .mine
            .template_timeout_seconds
            .unwrap_or(TEMPLATE_TIMEOUT);
        let node = Arc::new(HttpNodeClient::new(
            &self.node,
            self.request.clone(),
            Some(self.credential.clone()),
            Duration::from_secs(timeout),
            16 * 1024 * 1024,
        )?);
        let worker = |i| match &self.worker {
            Some(path) => {
                Arc::new(ProcessWorker::new(format!("worker-{i}"), path.clone())) as Arc<dyn Worker>
            }
            None => Arc::new(CpuWorker::new(format!("cpu-{i}"))) as Arc<dyn Worker>,
        };
        let options = CoordinatorOptions {
            total_batch_size: self.mine.batch_size.unwrap_or(2_000_000_000),
            ..Default::default()
        };
        let workers = (0..self.mine.workers.unwrap_or(1)).map(worker).collect();
        Ok(Coordinator::new(node, workers, options))
    }
}
fn event(value: Value) -> Result<()> {
    println!("{}", crate::tree::printable_json(&value.to_string()));
    std::io::stdout().flush()?;
    Ok(())
}
/// Work never expires on a clock: this only ends a round that hangs. A round
/// that took long counts for no more than a first one may.
fn deadline(longest: Duration, multiplier: u32) -> Duration {
    let first = Duration::from_secs(600);
    longest
        .min(first)
        .checked_mul(multiplier)
        .unwrap_or(Duration::MAX)
        .max(first)
}
async fn hold(duration: Duration, cancel: &CancellationToken) {
    tokio::select! {biased;_=cancel.cancelled()=>{},_=tokio::time::sleep(duration)=>{}}
}

/// The mining loop, until `cancel`. It needs no wallet key and signs nothing.
async fn mining_loop(options: Options, once: bool, cancel: &CancellationToken) -> Result<()> {
    let mut settings = Settings::read(&options)?;
    let mut coordinator = settings.coordinator()?;
    let mut longest = Duration::ZERO;
    loop {
        // Read again each round: a change applies to the next.
        match Settings::read(&options) {
            Ok(read) if read != settings => {
                coordinator = read.coordinator()?;
                settings = read;
                event(json!({"event":"mineSettings"}))?;
            }
            Ok(_) => {}
            Err(error) => event(json!({"event":"mineSettingsKept","error":format!("{error:#}")}))?,
        }
        let bound = deadline(
            longest,
            settings.mine.round_deadline_multiplier.unwrap_or(10),
        );
        let started = Instant::now();
        let round = cancel.child_token();
        let result = tokio::time::timeout(bound, coordinator.run_batch(&round)).await;
        round.cancel();
        let cycle = match result {
            Ok(cycle) => cycle,
            Err(_) => {
                event(
                    json!({"event":"roundDeadlineExceeded","milliseconds":bound.as_millis().min(u64::MAX as u128) as u64}),
                )?;
                if once {
                    anyhow::bail!("mining round deadline exceeded")
                }
                hold(Duration::from_secs(5), cancel).await;
                continue;
            }
        };
        let elapsed = started.elapsed();
        if matches!(
            cycle,
            Cycle::NoSolution { .. } | Cycle::Stale { .. } | Cycle::Submitted { .. }
        ) {
            longest = longest.max(elapsed);
        }
        event(serde_json::to_value(&cycle)?)?;
        if matches!(cycle, Cycle::Backoff) {
            event(json!({"event":"notMining","reason":"no usable work from the node"}))?;
        }
        if matches!(cycle, Cycle::Cancelled) || cancel.is_cancelled() {
            break;
        }
        let trouble = matches!(
            cycle,
            Cycle::NodeFailed { .. } | Cycle::WorkerFailed { .. } | Cycle::Backoff
        );
        if once {
            ensure!(!trouble, "mining round failed");
            break;
        }
        let submission = match &cycle {
            Cycle::Submitted { submission, .. } => Some(submission),
            _ => None,
        };
        // A child's block alone is no reason to wait.
        let refused = submission.is_some_and(|s| !s.accepted && s.disposition != "childOnly");
        if submission.is_some_and(|s| s.accepted) {
            hold(
                Duration::from_secs(settings.mine.min_block_interval_seconds.unwrap_or(0))
                    .saturating_sub(elapsed),
                cancel,
            )
            .await;
        } else if trouble || refused {
            hold(Duration::from_secs(5), cancel).await;
        }
    }
    event(json!({"event":"mineStopped","metrics":coordinator.metrics()}))?;
    Ok(())
}

/// Held by the loop that mines for this root; its file names the process.
fn owner(root: &std::path::Path) -> Result<Option<File>> {
    std::fs::create_dir_all(root.join("run"))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("run/mine-owner.lock"))?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(file)),
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}
/// A miner the Swift tool runs. It holds no lock: `mine start` records
/// `PID lattice`, and each round of any records its coordinator.
#[cfg(unix)]
fn another(root: &std::path::Path) -> Result<Option<i32>> {
    for file in [record(root), root.join("run/mine-coordinator.pid")] {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        let mut words = text.split_whitespace();
        let (Some(Ok(pid)), Some(name)) = (words.next().map(str::parse), words.next()) else {
            continue;
        };
        if pid > 1
            && crate::process::inspect(pid)?
                .is_some_and(|own| own.executable.rsplit('/').next() == Some(name))
        {
            return Ok(Some(pid));
        }
    }
    Ok(None)
}
#[cfg(unix)]
fn refuse_another(root: &std::path::Path) -> Result<()> {
    if let Some(pid) = another(root)? {
        anyhow::bail!(
            "this root is mined for already, by process {pid} of another lattice: stop it with that"
        );
    }
    Ok(())
}
fn record(root: &std::path::Path) -> PathBuf {
    root.join("run/mine.pid")
}
/// The loop in the foreground.
pub async fn run(options: Options, once: bool) -> Result<()> {
    let root = options.root().to_owned();
    // Refused before anything runs.
    Settings::read(&options)?;
    let _owner = owner(&root)?.context("this root is mined for already")?;
    #[cfg(unix)]
    refuse_another(&root)?;
    #[cfg(unix)]
    if let Some(own) = crate::process::inspect(std::process::id() as i32)? {
        lattice_node::config::write_private(&record(&root), &serde_json::to_vec(&own)?)?;
    }
    let cancel = CancellationToken::new();
    let stopped = cancel.clone();
    let signals = tokio::spawn(async move {
        let _ = crate::stop_signal().await;
        stopped.cancel();
    });
    let mined = mining_loop(options, once, &cancel).await;
    signals.abort();
    let _ = std::fs::remove_file(record(&root));
    mined
}
pub fn status(options: &Options) -> Result<Value> {
    let settings = Settings::read(options)?;
    let running = owner(options.root())?.is_none();
    #[cfg(unix)]
    let running = running || another(options.root())?.is_some();
    Ok(json!({"running": running, "node": settings.node, "settings": settings.mine}))
}
#[cfg(unix)]
pub use background::{start, stop};
#[cfg(unix)]
mod background {
    use super::*;
    use crate::process::{ProcessIdentity, inspect, matches, signal};
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
    };

    fn running(root: &std::path::Path) -> Result<Option<ProcessIdentity>> {
        let Ok(bytes) = std::fs::read(record(root)) else {
            return Ok(None);
        };
        // Cut short, or another tool's.
        let Ok(identity) = serde_json::from_slice(&bytes) else {
            return Ok(None);
        };
        Ok(matches(&identity)?.then_some(identity))
    }
    /// The loop as a process of its own, its output in `log/mine.log`.
    pub async fn start(options: &Options) -> Result<Value> {
        let root = options.root();
        Settings::read(options)?;
        ensure!(owner(root)?.is_some(), "this root is mined for already");
        refuse_another(root)?;
        std::fs::create_dir_all(root.join("log"))?;
        let log = root.join("log/mine.log");
        let output = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)?;
        let mut command = Command::new(std::env::current_exe()?);
        command.arg("--root").arg(root);
        if let Some(node) = &options.target.node {
            command.arg("--node").arg(node);
        }
        if let Some(file) = &options.target.credential {
            command.arg("--token-file").arg(std::path::absolute(file)?);
        }
        command.args(["mine", "run"]);
        if let Some(file) = &options.config {
            command.arg("--config").arg(std::path::absolute(file)?);
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output)
            .process_group(0)
            .spawn()?;
        let pid = child.id() as i32;
        let until = Instant::now() + Duration::from_secs(10);
        // Once it names itself it holds the root.
        while !matches!(running(root), Ok(Some(own)) if own.pid == pid) {
            let ended = child.try_wait()?.is_some();
            if ended || Instant::now() > until {
                let _ = child.kill();
                anyhow::bail!("mining did not start; see {}", log.display());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Ok(json!({"running": true, "pid": pid, "log": log}))
    }
    /// It ends its round; one that does not is ended.
    pub async fn stop(root: &std::path::Path) -> Result<bool> {
        let Some(own) = running(root)? else {
            refuse_another(root)?;
            ensure!(
                owner(root)?.is_some(),
                "a miner runs, but as another user, or {} is damaged",
                record(root).display()
            );
            return Ok(false);
        };
        signal(&own, libc::SIGTERM)?;
        let until = Instant::now() + Duration::from_secs(60);
        while inspect(own.pid)?.as_ref() == Some(&own) {
            if Instant::now() > until {
                signal(&own, libc::SIGKILL)?;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(true)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn options(root: &std::path::Path) -> Options {
        Options {
            target: Target::new(root, None, None).unwrap(),
            config: None,
        }
    }
    #[test]
    fn a_round_may_take_ten_minutes_and_slow_ones_do_not_add_up() {
        let bound = |seconds| deadline(Duration::from_secs(seconds), 10).as_secs();
        assert_eq!([0, 30, 90, 3000].map(bound), [600, 600, 900, 6000]);
    }
    #[test]
    fn settings_that_would_burn_rewards_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let options = options(root.path());
        std::fs::write(root.path().join(FILE_NAME), r#"{"listen":4001,"rpc":8080}"#).unwrap();
        let read = |mine: Value| {
            std::fs::write(root.path().join(SETTINGS_FILE), mine.to_string()).unwrap();
            Settings::read(&options).map(|_| ())
        };
        read(json!({"minWork":{"Nexus":"2^8"}})).unwrap();
        for wrong in [
            json!({"recipients":{"Nexus":"invalid"}}),
            json!({"recipient":{}}),
            json!({"minWork":{"Nexus":"0"}}),
            json!({"workers":0}),
        ] {
            assert!(read(wrong.clone()).is_err(), "{wrong}");
        }
    }
    #[test]
    fn settings_an_older_host_kept_with_the_nodes_go_on() {
        let root = tempfile::tempdir().unwrap();
        let old = json!({"listen":4001,"rpc":8080,"mine":{"enabled":true,"workers":3}});
        std::fs::write(root.path().join(FILE_NAME), old.to_string()).unwrap();
        assert_eq!(options(root.path()).load().unwrap().workers, Some(3));
        // The node may drop it now.
        std::fs::write(root.path().join(FILE_NAME), r#"{"listen":4001,"rpc":8080}"#).unwrap();
        assert_eq!(options(root.path()).load().unwrap().workers, Some(3));
    }
}
