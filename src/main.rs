use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};
#[cfg(unix)]
use lattice_ctl::service;
use lattice_ctl::{
    child, keys, mining,
    node::{OPERATOR, Target, scoped, segment},
    operate,
    transaction::{self, ActionPlan},
    tree,
};
use lattice_node::config::{Layer, MergedConfig, NEXUS, write_private};
use lattice_sdk::transactions::KeyType;
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    io::{IsTerminal, Write},
    path::PathBuf,
};

/// Run and operate a Lattice host, and sign transactions.
#[derive(Parser)]
#[command(name = "lattice", version)]
struct Cli {
    /// The host's directory.
    #[arg(long, global = true, default_value = ".")]
    root: PathBuf,
    /// Another node's operator listener, e.g. http://10.0.0.5:8090, instead
    /// of the node under --root.
    #[arg(long, global = true, alias = "rpc", requires = "token_file")]
    node: Option<String>,
    /// The file of the token for --node.
    #[arg(long, global = true, alias = "cookie")]
    token_file: Option<PathBuf>,
    /// The chain `rpc` and `tx` are for.
    #[arg(long, global = true, default_value = NEXUS)]
    chain: String,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Make a host: its directories, its identity and lattice.json.
    Init {
        #[arg(long, default_value_t = 4001)]
        listen: u16,
        #[arg(long, default_value_t = 8080)]
        rpc_port: u16,
        /// Start from no peer at all.
        #[arg(long)]
        no_default_peers: bool,
        /// A first peer, as publicKey@host:port, instead of the network's.
        #[arg(long, conflicts_with = "no_default_peers")]
        peer: Vec<String>,
    },
    /// The node's public key, and how peers name it.
    Identity,
    /// Run the node, in the foreground. It exits 0 once stopped, 75 to be
    /// started again and 78 when its settings are wrong.
    Up {
        #[arg(long)]
        node_binary: Option<PathBuf>,
        /// It always is.
        #[arg(long, hide = true)]
        foreground: bool,
    },
    /// Stop the node.
    Down,
    /// Restart the node, for what waits for it.
    Restart,
    /// Remove all chain data. The identity and the settings stay.
    Wipe,
    /// Each hosted chain, and what waits for a restart.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// The node's recent log lines.
    Logs {
        #[arg(long, default_value_t = 200)]
        tail: usize,
        /// The log of `mine start` instead.
        #[arg(long)]
        miner: bool,
    },
    /// Read and change the settings: lattice.json with config.d over it.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Replace one fragment of the settings, config.d/NAME.json, with a file.
    Apply {
        #[arg(long, short)]
        file: PathBuf,
        #[arg(long)]
        fragment: String,
    },
    /// Tokens for the node's listener for other machines.
    Tokens {
        #[command(subcommand)]
        command: TokensCommand,
    },
    /// Content the node keeps, serves and announces for you.
    Pins {
        #[command(subcommand)]
        command: PinsCommand,
    },
    /// Create, host and unhost child chains.
    Child {
        #[command(subcommand)]
        command: ChildCommand,
    },
    /// WASM policy modules.
    Policy {
        #[command(subcommand)]
        command: PolicyCommand,
    },
    /// Mine the node's chains.
    Mine {
        #[command(subcommand)]
        command: MineCommand,
    },
    /// Wallet key files.
    Key {
        #[command(subcommand)]
        command: KeyCommand,
    },
    /// Sign a transaction and send it.
    Tx {
        #[command(flatten)]
        options: TxOptions,
        #[command(subcommand)]
        command: TxCommand,
    },
    /// Ask the node's API for a path.
    Rpc {
        path: String,
        #[arg(long, default_value = "GET", value_parser = ["GET", "POST", "PUT", "DELETE"])]
        method: String,
        /// A JSON file to send.
        #[arg(long)]
        body: Option<PathBuf>,
    },
    #[cfg(unix)]
    /// Print systemd units for the node and its miner.
    EmitSystemd {
        #[arg(long, default_value = "/usr/local/bin/lattice")]
        binary: PathBuf,
    },
    #[cfg(unix)]
    /// Print a launchd job (macOS) for the node.
    EmitLaunchd {
        #[arg(long, default_value = "/usr/local/bin/lattice")]
        binary: PathBuf,
        #[arg(long, default_value = "build.lattice.node")]
        label: String,
    },
}
#[derive(Subcommand)]
enum ConfigCommand {
    /// Print the settings, one of them (a.b.c), or one fragment.
    Get {
        key: Option<String>,
        /// `lattice` is lattice.json.
        #[arg(long)]
        fragment: Option<String>,
    },
    /// Change settings in the operator fragment: a.b.c=value.
    Set {
        #[arg(required_unless_present = "patch", conflicts_with = "patch")]
        assignments: Vec<String>,
        /// A JSON merge patch instead.
        #[arg(long)]
        patch: Option<String>,
    },
    /// Remove settings from the operator fragment.
    Unset {
        #[arg(required = true)]
        keys: Vec<String>,
    },
}
#[derive(Subcommand)]
enum PolicyCommand {
    /// Print a module's CID, as a spec's wasmPolicies names it.
    Cid {
        file: PathBuf,
        /// Print the whole entry for the spec, once the module is checked.
        #[arg(long)]
        entry: bool,
        #[arg(long, default_value = "transaction", value_parser = ["transaction", "action"])]
        scope: String,
    },
}
#[derive(Subcommand)]
enum TokensCommand {
    List,
    /// Make a token. It is shown this once.
    Create {
        name: String,
        /// admin (everything) or read (every GET).
        #[arg(long, required_unless_present = "route", conflicts_with = "route")]
        role: Option<String>,
        /// A route it may use instead, e.g. "PUT /config/fragments/{name}".
        #[arg(long)]
        route: Vec<String>,
        /// A new file for it, which only you can read.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    Revoke {
        name: String,
    },
}
#[derive(Subcommand)]
enum PinsCommand {
    List,
    Add {
        cid: String,
        /// Get it from peers first.
        #[arg(long)]
        fetch: bool,
    },
    Remove {
        cid: String,
    },
}
#[derive(Subcommand)]
enum MineCommand {
    /// Mine in the background.
    #[cfg(unix)]
    Start(MineOptions),
    #[cfg(unix)]
    Stop,
    /// Mine in the foreground.
    Run {
        #[command(flatten)]
        options: MineOptions,
        /// One round.
        #[arg(long)]
        once: bool,
    },
    Status(MineOptions),
}
#[derive(Args)]
struct MineOptions {
    /// The miner's settings, instead of miner.json in the root.
    #[arg(long)]
    config: Option<PathBuf>,
}
#[derive(Subcommand)]
enum ChildCommand {
    /// Create a chain and host it. Its first block is mined with the parent's.
    Create {
        path: String,
        /// A ChainSpec as JSON, instead of the next three.
        #[arg(long, conflicts_with_all = ["block_time", "reward", "premine"])]
        spec: Option<PathBuf>,
        /// Milliseconds.
        #[arg(long, default_value_t = 10000)]
        block_time: u64,
        #[arg(long, default_value_t = 1000)]
        reward: u64,
        /// Blocks of rewards paid at the start.
        #[arg(long, default_value_t = 0)]
        premine: u64,
        #[arg(long)]
        premine_to: Option<String>,
        /// A WASM module the spec names.
        #[arg(long)]
        policy_module: Vec<PathBuf>,
        /// Signed transactions for the first block, as a JSON array.
        #[arg(long)]
        genesis_transactions: Option<PathBuf>,
    },
    /// Host a chain that exists. It is synced from its peers.
    Host { path: String },
    /// Stop hosting a chain. The node lets go of its data.
    Unhost { path: String },
    /// Build the chain's next block and pay the parent's miners to carry it.
    /// Miners that host the chain carry their own block of it instead.
    Commit {
        path: String,
        #[arg(long)]
        key: PathBuf,
        #[arg(long)]
        fee: Option<u64>,
        #[arg(long, default_value_t = 3000)]
        poll_ms: u64,
        #[arg(long)]
        timeout_seconds: Option<u64>,
    },
}
#[derive(Clone, Copy, clap::ValueEnum)]
enum Scheme {
    Ed25519,
    #[value(name = "slh-dsa-sha2-128s")]
    SlhDsa,
}
impl From<Scheme> for KeyType {
    fn from(scheme: Scheme) -> Self {
        match scheme {
            Scheme::Ed25519 => Self::Ed25519,
            Scheme::SlhDsa => Self::SlhDsaSha2_128s,
        }
    }
}
#[derive(Subcommand)]
enum KeyCommand {
    /// Make a key file. An existing file is never overwritten.
    Generate {
        #[arg(long)]
        out: PathBuf,
        /// What it signs with. slh-dsa-sha2-128s is hash-based: its security
        /// rests on SHA-256 alone, and its signatures are 7,856 bytes.
        #[arg(long = "type", value_enum, default_value_t = Scheme::Ed25519)]
        scheme: Scheme,
    },
    Show {
        #[arg(long)]
        key: PathBuf,
    },
}
#[derive(Args)]
struct TxOptions {
    #[arg(long, global = true)]
    key: Option<PathBuf>,
    #[arg(long, global = true)]
    nonce: Option<u64>,
    #[arg(long, global = true)]
    fee: Option<u64>,
    #[arg(long, global = true)]
    dry_run: bool,
}
#[derive(Subcommand)]
enum TxCommand {
    Send {
        #[arg(long)]
        to: String,
        #[arg(long)]
        amount: u64,
    },
    Deposit {
        #[arg(long)]
        swap_nonce: u64,
        #[arg(long)]
        demand: u64,
        #[arg(long)]
        lock: u64,
    },
    Receipt {
        #[arg(long)]
        swap_nonce: u64,
        #[arg(long)]
        demand: u64,
        #[arg(long)]
        demander: String,
        #[arg(long)]
        directory: String,
    },
    Withdraw {
        #[arg(long)]
        swap_nonce: u64,
        #[arg(long)]
        demand: u64,
        #[arg(long)]
        demander: String,
        #[arg(long)]
        amount: u64,
        #[arg(long)]
        to: Option<String>,
    },
    CommitChild {
        #[arg(long)]
        directory: String,
        #[arg(long)]
        block: String,
        #[arg(long)]
        parent_state: String,
        #[arg(long)]
        previous: Option<String>,
    },
}
impl From<TxCommand> for ActionPlan {
    fn from(value: TxCommand) -> Self {
        match value {
            TxCommand::Send { to, amount } => Self::Send { to, amount },
            TxCommand::Deposit {
                swap_nonce,
                demand,
                lock,
            } => Self::Deposit {
                nonce: swap_nonce,
                demand,
                lock,
            },
            TxCommand::Receipt {
                swap_nonce,
                demand,
                demander,
                directory,
            } => Self::Receipt {
                nonce: swap_nonce,
                demand,
                demander,
                directory,
            },
            TxCommand::Withdraw {
                swap_nonce,
                demand,
                demander,
                amount,
                to,
            } => Self::Withdraw {
                nonce: swap_nonce,
                demand,
                demander,
                amount,
                to,
            },
            TxCommand::CommitChild {
                directory,
                block,
                parent_state,
                previous,
            } => Self::CommitChild {
                directory,
                block,
                parent_state,
                previous,
            },
        }
    }
}
fn output(value: &impl serde::Serialize) -> Result<()> {
    let text = serde_json::to_string_pretty(value)?;
    println!("{}", tree::printable_json(&text));
    Ok(())
}
fn json_file(path: &PathBuf) -> Result<Value> {
    let bytes = std::fs::read(path).with_context(|| path.display().to_string())?;
    serde_json::from_slice(&bytes).with_context(|| format!("{} is not JSON", path.display()))
}
#[tokio::main]
async fn main() {
    if let Err(error) = run(Cli::parse()).await {
        eprintln!("error: {}", tree::printable(&format!("{error:#}")));
        std::process::exit(1);
    }
}
async fn run(cli: Cli) -> Result<()> {
    let target = Target::new(&cli.root, cli.node, cli.token_file)?;
    let layout = &target.layout;
    match cli.command {
        Command::Init {
            listen,
            rpc_port,
            no_default_peers,
            peer,
        } => {
            let peers = (no_default_peers || !peer.is_empty()).then_some(peer.as_slice());
            output(&tree::init(layout, listen, rpc_port, peers)?)
        }
        Command::Identity => output(&tree::identity(layout)?),
        Command::Up { node_binary, .. } => tree::up(layout, node_binary),
        Command::Down => {
            println!(
                "{}",
                match target.running().await? {
                    None => "not running",
                    Some(rpc) if rpc.stop(&target).await? => "stopped",
                    Some(_) => "stopped; whatever runs the node started it again",
                }
            );
            Ok(())
        }
        Command::Restart => {
            target
                .must_run()
                .await?
                .restart(&target, "/restart")
                .await?;
            println!("the node is back");
            Ok(())
        }
        Command::Wipe => tree::wipe(&target).await,
        Command::Status { json } => {
            let status = tree::status(&target).await?;
            if json {
                return output(&status);
            }
            print!("{}", tree::table(&status));
            Ok(())
        }
        Command::Logs { tail, miner: true } => {
            let log = layout.root.join("log/mine.log");
            let text = std::fs::read_to_string(&log).with_context(|| log.display().to_string())?;
            let lines: Vec<_> = text.lines().collect();
            for line in &lines[lines.len().saturating_sub(tail)..] {
                println!("{}", tree::printable(line));
            }
            Ok(())
        }
        Command::Logs { tail, .. } => {
            let running = target.running().await?;
            let rpc = running.context(
                "the node is not running; its log is where whatever ran it put it (journalctl -u lattice-tree, say)",
            )?;
            let text = rpc.text(&format!("/logs?tail={tail}")).await?;
            print!("{}", tree::printable(&text));
            Ok(())
        }
        Command::Config { command } => config(&target, command).await,
        Command::Apply { file, fragment } => {
            let bytes = std::fs::read(&file).with_context(|| file.display().to_string())?;
            let object = Layer::parse(&fragment, &bytes)?.object;
            tree::report(&target.put_fragment(&fragment, &object).await?, None)
        }
        Command::Tokens { command } => tokens(&target, command).await,
        Command::Pins { command } => pins(&target, command).await,
        Command::Child { command } => children(&target, command).await,
        Command::Policy {
            command: PolicyCommand::Cid { file, entry, scope },
        } => {
            let policy = child::policy(&file, &scope, entry)?;
            if entry {
                return output(&policy);
            }
            println!("{}", policy.module_cid);
            Ok(())
        }
        Command::Mine { command } => mine(target, command).await,
        Command::Key { command } => match command {
            KeyCommand::Generate { out, scheme } => output(&keys::generate(&out, scheme.into())?),
            KeyCommand::Show { key } => output(&keys::PublicKeyInfo::from(&keys::load(&key)?)),
        },
        Command::Tx { options, command } => sign(&target, &cli.chain, options, command).await,
        Command::Rpc { path, method, body } => {
            let body = body.as_ref().map(json_file).transpose()?;
            let path = scoped(&path, &cli.chain);
            let rpc = target.must_run().await?;
            let method: Method = method.parse()?;
            let answer = rpc.exchange(method.clone(), &path, body.as_ref(), None);
            let bytes = answer.await?.body(&method, &path)?;
            match serde_json::from_slice::<Value>(&bytes) {
                Ok(value) => output(&value),
                // The logs or a volume, say.
                Err(_) if !std::io::stdout().is_terminal() => {
                    Ok(std::io::stdout().write_all(&bytes)?)
                }
                Err(_) => {
                    let text = std::str::from_utf8(&bytes)
                        .context("the answer is not text; send it to a file")?;
                    print!("{}", tree::printable(text));
                    Ok(())
                }
            }
        }
        #[cfg(unix)]
        Command::EmitSystemd { binary } => {
            MergedConfig::load(&layout.root)?;
            print!("{}", service::systemd(&layout.root, &binary)?);
            Ok(())
        }
        #[cfg(unix)]
        Command::EmitLaunchd { binary, label } => {
            MergedConfig::load(&layout.root)?;
            print!("{}", service::launchd(&layout.root, &binary, &label)?);
            Ok(())
        }
    }
}
async fn config(target: &Target, command: ConfigCommand) -> Result<()> {
    let patch = match command {
        ConfigCommand::Get { key, fragment } => {
            let value = match fragment {
                Some(name) => {
                    let fragment = target.fragment(&name).await?;
                    fragment
                        .with_context(|| format!("no fragment {name}"))?
                        .into()
                }
                None => {
                    let config = target.config().await?;
                    for note in tree::notes(&config["status"]) {
                        eprintln!("{}", tree::printable(&note));
                    }
                    config["spec"].clone()
                }
            };
            return match key {
                Some(key) => {
                    let member = operate::member(&value, &key);
                    output(member.with_context(|| format!("{key} is not set"))?)
                }
                None => output(&value),
            };
        }
        ConfigCommand::Set {
            patch: Some(patch), ..
        } => serde_json::from_str(&patch).context("--patch")?,
        ConfigCommand::Set { assignments, .. } => operate::setting(&assignments)?,
        ConfigCommand::Unset { keys } => operate::unsetting(&keys)?,
    };
    let patch = patch.as_object().context("a patch is one JSON object")?;
    let config = target
        .edit_fragment(OPERATOR, |object, _| {
            operate::merge(object, patch);
            Ok(())
        })
        .await?;
    tree::report(&config, None)
}
async fn tokens(target: &Target, command: TokensCommand) -> Result<()> {
    let rpc = target.must_run().await?;
    match command {
        TokensCommand::List => output(&rpc.get("/tokens").await?["tokens"]),
        TokensCommand::Create {
            name,
            role,
            route,
            out,
        } => {
            // Before it is made: it is told once.
            if let Some(out) = &out {
                ensure!(!out.try_exists()?, "{} is there already", out.display());
            }
            let wanted = match role {
                Some(role) => json!({"name": name, "role": role}),
                None => json!({"name": name, "routes": route}),
            };
            let made = rpc.send(Method::POST, "/tokens", Some(&wanted)).await?;
            let token = made["token"].as_str().context("the node gave no token")?;
            ensure!(
                token.bytes().all(|b| b.is_ascii_graphic()),
                "the node gave no token"
            );
            match out {
                None => println!("{token}"),
                Some(out) => {
                    write_private(&out, format!("{token}\n").as_bytes()).with_context(|| {
                        format!(
                            "the token is made but not kept; revoke {name}: {}",
                            out.display()
                        )
                    })?;
                    println!("written to {}", out.display());
                }
            }
            Ok(())
        }
        TokensCommand::Revoke { name } => {
            rpc.send(
                Method::DELETE,
                &format!("/tokens/{}", segment(&name)?),
                None,
            )
            .await?;
            println!("revoked {name}");
            Ok(())
        }
    }
}
async fn pins(target: &Target, command: PinsCommand) -> Result<()> {
    let rpc = target.must_run().await?;
    match command {
        PinsCommand::List => output(&rpc.get("/pins").await?["pins"]),
        PinsCommand::Add { cid, fetch } => {
            let body = match fetch {
                true => rpc.get(&format!("/fetch/{}", segment(&cid)?)).await?,
                false => json!({"cid": cid}),
            };
            rpc.send(Method::POST, "/pins", Some(&body)).await?;
            println!("pinned {cid}");
            Ok(())
        }
        PinsCommand::Remove { cid } => {
            rpc.send(Method::DELETE, &format!("/pins/{}", segment(&cid)?), None)
                .await?;
            println!("unpinned {cid}");
            Ok(())
        }
    }
}
async fn children(target: &Target, command: ChildCommand) -> Result<()> {
    let line = match command {
        ChildCommand::Create {
            path,
            spec,
            block_time,
            reward,
            premine,
            premine_to,
            policy_module,
            genesis_transactions,
        } => {
            let options = child::Create {
                path: path.clone(),
                spec,
                policy_modules: policy_module,
                block_time,
                reward,
                premine,
                premine_to,
                genesis_transactions,
            };
            match child::create(target, options).await? {
                true => format!("{path}: created; its first block is mined with its parent's"),
                false => format!("{path}: created before, just so; hosted"),
            }
        }
        ChildCommand::Host { path } => {
            child::host(target, &path).await?;
            format!("{path}: hosted")
        }
        ChildCommand::Unhost { path } => child::unhost(target, &path).await?,
        ChildCommand::Commit {
            path,
            key,
            fee,
            poll_ms,
            timeout_seconds,
        } => {
            let options = child::Commit {
                path,
                key,
                fee,
                poll_ms,
                timeout_seconds,
            };
            return child::commit(target, options).await;
        }
    };
    println!("{}", tree::printable(&line));
    Ok(())
}
async fn mine(target: Target, command: MineCommand) -> Result<()> {
    let options = |target, options: MineOptions| mining::Options {
        target,
        config: options.config,
    };
    match command {
        #[cfg(unix)]
        MineCommand::Start(given) => output(&mining::start(&options(target, given)).await?),
        #[cfg(unix)]
        MineCommand::Stop => {
            let stopped = mining::stop(&target.layout.root).await?;
            println!("{}", if stopped { "stopped" } else { "not running" });
            Ok(())
        }
        MineCommand::Run {
            options: given,
            once,
        } => mining::run(options(target, given), once).await,
        MineCommand::Status(given) => output(&mining::status(&options(target, given))?),
    }
}
async fn sign(target: &Target, chain: &str, options: TxOptions, command: TxCommand) -> Result<()> {
    // A host signs only for what it hosts: a misspelt chain is no chain.
    if target.node.is_none()
        && let Ok(config) = MergedConfig::load(&target.layout.root)
    {
        ensure!(
            config.tree.get(chain).is_some(),
            "{chain} is not hosted here"
        );
    }
    let key = options.key.context("--key names the file to sign with")?;
    let signer = keys::load(&key)?;
    let rpc = match (options.nonce, options.fee, options.dry_run) {
        (Some(_), Some(_), true) => None,
        _ => Some(target.must_run().await?),
    };
    let asked = || rpc.as_ref().context("no node");
    let nonce = match options.nonce {
        Some(nonce) => nonce,
        None => asked()?.nonce(signer.address(), chain).await?,
    };
    let fee = match options.fee {
        Some(fee) => fee,
        None => asked()?.fee(chain).await?,
    };
    let body = transaction::compose(&signer, command.into(), chain, nonce, fee)?;
    let (signatures, payload) = transaction::signed(&signer, &body)?;
    if options.dry_run {
        return output(&payload);
    }
    let sent = transaction::submit(asked()?, &signatures, &body).await?;
    output(
        &json!({"transactionCID": sent["transactionCID"], "mempoolCount": sent["mempoolCount"],
        "chainPath": body.chain_path, "signer": signer.address(), "nonce": nonce.to_string(), "fee": fee.to_string()}),
    )
}
