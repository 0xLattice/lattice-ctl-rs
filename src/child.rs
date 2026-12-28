//! Child chains: creating, hosting, and carrying one's blocks on its parent.
use crate::{
    keys,
    node::{OPERATOR, Target},
    transaction::{self, ActionPlan},
    tree::report,
};
use anyhow::{Context, Result, bail, ensure};
use lattice_node::config::write_private;
use lattice_sdk::primitives::*;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub struct Create {
    pub path: String,
    pub spec: Option<PathBuf>,
    pub policy_modules: Vec<PathBuf>,
    pub block_time: u64,
    pub reward: u64,
    pub premine: u64,
    pub premine_to: Option<String>,
    pub genesis_transactions: Option<PathBuf>,
}
fn read(file: &Path) -> Result<Vec<u8>> {
    std::fs::read(file).with_context(|| file.display().to_string())
}
/// Lists the chain in the operator fragment, unless it is.
pub async fn host(target: &Target, path: &str) -> Result<()> {
    let config = target
        .edit_fragment(OPERATOR, |object, _| {
            let chains = object.entry("hostedChains").or_insert_with(|| json!([]));
            let chains = chains
                .as_array_mut()
                .context("hostedChains is not a list")?;
            if !chains.iter().any(|chain| chain == path) {
                chains.push(path.into());
            }
            Ok(())
        })
        .await?;
    report(&config, Some(path))
}
/// Takes it out of the operator fragment. Says so where it stays hosted.
pub async fn unhost(target: &Target, path: &str) -> Result<String> {
    let row = |config: &Value| {
        let mut rows = config["status"]["chains"].as_array().into_iter().flatten();
        rows.find(|row| row["path"] == path)
            .cloned()
            .unwrap_or_default()
    };
    let named = |list: &Value| {
        let names = list
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str);
        names.collect::<Vec<_>>().join(", ")
    };
    let config = target
        .edit_fragment(OPERATOR, |object, current| {
            let listed = object.get_mut("hostedChains").and_then(Value::as_array_mut);
            if let Some(chains) = listed
                && chains.iter().any(|chain| chain == path)
            {
                chains.retain(|chain| chain != path);
                return Ok(());
            }
            let row = row(current);
            match (named(&row["impliedBy"]), named(&row["from"])) {
                (below, _) if !below.is_empty() => {
                    bail!("{path} is hosted for {below}: unhost those")
                }
                (_, from) if !from.is_empty() => {
                    bail!("{path} is listed by {from}, not by {OPERATOR}: change it there")
                }
                _ => bail!("{path} is not hosted"),
            }
        })
        .await?;
    report(&config, None)?;
    let row = row(&config);
    let (below, from) = (named(&row["impliedBy"]), named(&row["from"]));
    Ok(if !below.is_empty() {
        format!("{path}: still hosted for {below}")
    } else if !from.is_empty() {
        format!("{path}: still hosted, listed by {from}")
    } else {
        format!("{path}: no longer hosted; the node lets go of its data")
    })
}
/// How a spec names a module; `checked` as the node will.
pub fn policy(file: &Path, scope: &str, checked: bool) -> Result<WasmPolicyRef> {
    let module = WasmPolicyModule { bytes: read(file)? };
    let scope: PolicyScope = serde_json::from_value(scope.into())?;
    let policy = WasmPolicyRef {
        module_cid: content_id(&module)?,
        source_cid: None,
        abi_version: lattice_wasm::WasmPolicy::ABI_VERSION,
        scope,
        entrypoint: scope.default_entrypoint().into(),
    };
    if checked {
        lattice_wasm::WasmPolicy::new(&module.bytes, policy.abi_version, &policy.entrypoint)
            .with_context(|| {
                format!(
                    "{} is not a module for {}",
                    file.display(),
                    policy.entrypoint
                )
            })?;
    }
    Ok(policy)
}
/// The node checks it all; this puts it together.
pub async fn create(target: &Target, options: Create) -> Result<bool> {
    use base64::Engine;
    let spec: Value = match &options.spec {
        Some(file) => serde_json::from_slice(&read(file)?).context("the spec")?,
        None => serde_json::to_value(ChainSpec {
            max_number_of_transactions_per_block: 1000,
            max_state_growth: 1_000_000,
            max_block_size: 1_000_000,
            premine: options.premine,
            target_block_time: options.block_time,
            initial_reward: options.reward,
            halving_interval: 1_000_000,
            half_life: 100,
            wasm_policies: vec![],
        })?,
    };
    let mut chain = json!({"path": options.path, "spec": spec});
    if let Some(to) = options.premine_to {
        chain["premineTo"] = to.into();
    }
    if let Some(file) = options.genesis_transactions {
        let transactions: Value = serde_json::from_slice(&read(&file)?)?;
        chain["genesisTransactions"] = transactions;
    }
    if !options.policy_modules.is_empty() {
        let encoded =
            |file: &PathBuf| Ok(base64::engine::general_purpose::STANDARD.encode(read(file)?));
        let modules = options.policy_modules.iter().map(encoded);
        chain["policyModules"] = modules.collect::<Result<Vec<String>>>()?.into();
    }
    let created = target.create_chain(&chain).await?;
    host(target, &options.path).await?;
    Ok(created)
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Built {
    #[serde(rename = "blockCID")]
    block_cid: String,
    parent_state: String,
    previous: Option<String>,
    submit: Value,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadCommitment {
    parent_state: String,
    value: Option<String>,
}
#[derive(Debug, PartialEq)]
enum Step {
    Done,
    Wait,
    Read,
    Commit,
    Build,
}
fn step(
    pushed: Option<&str>,
    read: Option<&ReadCommitment>,
    built: Option<&Built>,
    accepted: bool,
) -> Result<Step> {
    match pushed {
        Some("tree") => return Ok(Step::Done),
        Some("pending" | "awaiting") => return Ok(Step::Wait),
        None | Some("dropped") => {}
        _ => anyhow::bail!("unknown child push status"),
    }
    let Some(read) = read else {
        return Ok(Step::Read);
    };
    if let Some(built) = built {
        if read.parent_state == built.parent_state {
            return Ok(if accepted { Step::Wait } else { Step::Commit });
        }
        if read.value.as_deref() == Some(&format!("{}@{}", built.block_cid, built.parent_state)) {
            return Ok(Step::Wait);
        }
    }
    Ok(Step::Build)
}
#[derive(Serialize, Deserialize)]
struct Prepared {
    body: TransactionBody,
    signatures: BTreeMap<String, String>,
}
#[derive(Default, Serialize, Deserialize)]
struct Journal {
    chain: String,
    signer: String,
    built: Option<Built>,
    accepted: bool,
    prepared: Option<Prepared>,
    done: bool,
}
pub struct Commit {
    pub path: String,
    pub key: PathBuf,
    pub fee: Option<u64>,
    pub poll_ms: u64,
    pub timeout_seconds: Option<u64>,
}
/// In one run: the node says when another is needed, and each pays a fee.
const MOST_SIGNED: usize = 10;
fn emit(value: Value) {
    println!("{}", crate::tree::printable_json(&value.to_string()));
}
/// Builds the child's next block, commits it on the parent, and pushes it
/// until a parent block that carries it is weighed. What was signed is kept,
/// so that one cut short goes on with the same.
pub async fn commit(target: &Target, options: Commit) -> Result<()> {
    use fs2::FileExt;
    ensure!(
        (10..=60000).contains(&options.poll_ms),
        "--poll-ms is 10 to 60000"
    );
    let path = transaction::chain_path(&options.path)?;
    let (directory, parent) = path.split_last().context("no chain")?;
    ensure!(!parent.is_empty(), "{} is not a child chain", options.path);
    let parent = parent.join("/");
    let signer = keys::load(&options.key)?;
    let rpc = target.must_run().await?;
    // A token may reach only what a commit needs, which this is not.
    if let Ok(hosted) = rpc.get("/hosted-chains").await {
        ensure!(
            hosted["chains"]
                .as_array()
                .is_some_and(|chains| chains.iter().any(|chain| *chain == options.path)),
            "the node does not host {}: `lattice child host {0}` first",
            options.path
        );
    }
    let fee = match options.fee {
        Some(fee) => fee,
        None => rpc.fee(&parent).await?,
    };
    let run = target.layout.root.join("run");
    std::fs::create_dir_all(&run)?;
    let journal_path = {
        let spec = target.layout.spec_file(&options.path, ".json");
        let name = spec.file_name().unwrap_or_default().to_string_lossy();
        run.join(format!("child-{name}"))
    };
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(journal_path.with_extension("lock"))?;
    lock.try_lock_exclusive()
        .context("this chain's blocks are being committed already")?;
    let mut journal = match std::fs::read(&journal_path) {
        Ok(bytes) => serde_json::from_slice::<Journal>(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Journal::default(),
        Err(error) => return Err(error.into()),
    };
    // One that ended begins with another block.
    if journal.done || journal.chain.is_empty() {
        journal = Journal {
            chain: options.path.clone(),
            signer: signer.address().into(),
            ..Default::default()
        };
    }
    ensure!(
        journal.chain == options.path && journal.signer == signer.address(),
        "{} holds a commit that {} signed and that has not ended: go on with that key, or remove the file to begin again",
        journal_path.display(),
        journal.signer
    );
    let save = |journal: &Journal| -> Result<()> {
        Ok(write_private(&journal_path, &serde_json::to_vec(journal)?)?)
    };
    let started = Instant::now();
    let mut signed = 0;
    let rounds = async {
        loop {
            let round = async {
                let mut pushed = None;
                if let Some(built) = &journal.built {
                    let answer = rpc
                        .send(Method::POST, "/child-blocks", Some(&built.submit))
                        .await?;
                    ensure!(
                        answer["blockCID"].as_str() == Some(&built.block_cid),
                        "the node answered for another block"
                    );
                    let status = answer["status"]
                        .as_str()
                        .context("the push has no status")?;
                    pushed = Some(status.to_owned());
                    emit(answer);
                }
                let mut next = step(
                    pushed.as_deref(),
                    None,
                    journal.built.as_ref(),
                    journal.accepted,
                )?;
                if next == Step::Read {
                    let read = rpc
                        .of_chain("/child-blocks/commitment", &options.path)
                        .await?;
                    let read: ReadCommitment = serde_json::from_value(read)?;
                    // Taken is not kept: a node that restarted may have lost
                    // it. The same is sent again while its nonce is unused.
                    if journal.accepted
                        && journal
                            .built
                            .as_ref()
                            .is_some_and(|built| built.parent_state == read.parent_state)
                        && let Some(prepared) = &journal.prepared
                        && rpc
                            .nonce(signer.address(), &parent)
                            .await
                            .is_ok_and(|nonce| nonce == prepared.body.nonce)
                    {
                        journal.accepted = false;
                        save(&journal)?;
                    }
                    next = step(
                        pushed.as_deref(),
                        Some(&read),
                        journal.built.as_ref(),
                        journal.accepted,
                    )?;
                }
                if next == Step::Done {
                    journal.done = true;
                    save(&journal)?;
                    return Ok::<_, anyhow::Error>(true);
                }
                if next == Step::Build {
                    let wanted = json!({"chainPath": path, "recipient": signer.address()});
                    let built = rpc
                        .send(Method::POST, "/child-blocks/build", Some(&wanted))
                        .await?;
                    let built: Built = serde_json::from_value(built)?;
                    ensure!(
                        standard_cid(&built.block_cid)
                            && standard_cid(&built.parent_state)
                            && built.submit["chainPath"] == json!(path),
                        "the node built something else"
                    );
                    journal.built = Some(built);
                    journal.accepted = false;
                    journal.prepared = None;
                    save(&journal)?;
                    next = Step::Commit;
                }
                if next == Step::Commit {
                    if journal.prepared.is_none() {
                        if signed == MOST_SIGNED {
                            return Ok(true);
                        }
                        let built = journal.built.as_ref().context("nothing is built")?;
                        let nonce = rpc.nonce(signer.address(), &parent).await?;
                        let plan = ActionPlan::CommitChild {
                            directory: directory.clone(),
                            block: built.block_cid.clone(),
                            parent_state: built.parent_state.clone(),
                            previous: built.previous.clone(),
                        };
                        let body = transaction::compose(&signer, plan, &parent, nonce, fee)?;
                        let (signatures, _) = transaction::signed(&signer, &body)?;
                        journal.prepared = Some(Prepared { body, signatures });
                        save(&journal)?;
                        signed += 1;
                    }
                    // Just what was signed, never another nonce.
                    let prepared = journal.prepared.as_ref().context("nothing is signed")?;
                    let sent =
                        transaction::submit(&rpc, &prepared.signatures, &prepared.body).await?;
                    let nonce = prepared.body.nonce.to_string();
                    journal.accepted = true;
                    save(&journal)?;
                    emit(json!({"event":"childCommitSubmitted",
                        "transactionCID":sent["transactionCID"],"nonce":nonce}));
                }
                Ok(false)
            };
            match round.await {
                Ok(true) if journal.done => return Ok(()),
                Ok(true) => bail!(
                    "{MOST_SIGNED} commits were signed and none was weighed; do the parent's miners host this chain themselves?"
                ),
                Ok(false) => {}
                Err(error) => {
                    emit(json!({"event":"childCommitRetry","error":format!("{error:#}")}));
                }
            }
            if options
                .timeout_seconds
                .is_some_and(|seconds| started.elapsed() >= Duration::from_secs(seconds))
            {
                bail!("not weighed in time; run it again to go on with the same block");
            }
            tokio::time::sleep(Duration::from_millis(options.poll_ms)).await;
        }
    };
    tokio::select! {
        ended = rounds => ended,
        stopped = crate::stop_signal() => {
            stopped?;
            emit(json!({"event":"childCommitCancelled","journalRetained":true}));
            Ok(())
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commit_steps_preserve_carried_candidates() {
        let built = Built {
            block_cid: "block".into(),
            parent_state: "state".into(),
            previous: None,
            submit: json!({}),
        };
        let read = ReadCommitment {
            parent_state: "state".into(),
            value: None,
        };
        assert_eq!(
            step(Some("tree"), None, Some(&built), false).unwrap(),
            Step::Done
        );
        for status in ["pending", "awaiting"] {
            assert_eq!(
                step(Some(status), None, Some(&built), false).unwrap(),
                Step::Wait
            );
        }
        assert_eq!(
            step(Some("dropped"), None, Some(&built), false).unwrap(),
            Step::Read
        );
        assert_eq!(
            step(None, Some(&read), Some(&built), false).unwrap(),
            Step::Commit
        );
        assert_eq!(
            step(None, Some(&read), Some(&built), true).unwrap(),
            Step::Wait
        );
        let advanced = ReadCommitment {
            parent_state: "next".into(),
            value: Some("block@state".into()),
        };
        assert_eq!(
            step(Some("dropped"), Some(&advanced), Some(&built), false).unwrap(),
            Step::Wait
        );
        assert_eq!(step(None, Some(&read), None, false).unwrap(), Step::Build);
        assert!(step(Some("invented"), None, None, false).is_err());
    }
}
