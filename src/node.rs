//! The node a command is for: the one under a root, by its loopback API and
//! cookie, or another machine's, by its operator listener and a token.
//!
//! A node that runs is asked. For one that does not, its files are changed,
//! under its storage lock, so that it does not start meanwhile.
use anyhow::{Context, Result, bail, ensure};
use lattice_mining::{authorization, is_private};
use lattice_node::{
    config::{
        FILE_NAME, FRAGMENTS_DIRECTORY, Layer, Layout, MergedConfig, valid_fragment_name,
        write_durably,
    },
    runtime::{creation, operator_config, tokens::Tokens},
    storage::{StorageDirectoryLock, StoreError, stopped_holds_blocks},
};
use reqwest::Method;
use serde_json::{Map, Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use url::Url;

/// The fragment people change; tools have their own.
pub const OPERATOR: &str = "operator";
/// For a node to answer once it starts, or to go once it is asked to.
const PATIENCE: Duration = Duration::from_secs(180);
/// The most a node is believed to ask: it may be anyone's, and what it names
/// is signed.
const HIGHEST_FEE: u64 = 1000;
const LARGEST_ANSWER: usize = 64 * 1024 * 1024;

pub struct Target {
    pub layout: Layout,
    /// Another node's URL.
    pub node: Option<String>,
    /// The file of its token; without one, the cookie under the root.
    pub credential: Option<PathBuf>,
}
impl Target {
    pub fn new(root: &Path, node: Option<String>, credential: Option<PathBuf>) -> Result<Self> {
        ensure!(
            node.is_none() || credential.is_some(),
            "--node needs --token-file"
        );
        Ok(Self {
            layout: Layout::new(std::path::absolute(root)?),
            node,
            credential,
        })
    }
    /// Keeps the node from starting, and other commands from changing it.
    fn stopped(&self) -> Result<StorageDirectoryLock> {
        let root = &self.layout.root;
        ensure!(
            root.join(FILE_NAME).is_file() || root.join(FRAGMENTS_DIRECTORY).is_dir(),
            "{} is not a host's directory: it has no {FILE_NAME} and no {FRAGMENTS_DIRECTORY}",
            root.display()
        );
        match StorageDirectoryLock::acquire_soon(self.layout.storage()) {
            Err(StoreError::DirectoryInUse) => {
                bail!("a node started meanwhile, or another command changes it; try again")
            }
            locked => Ok(locked?),
        }
    }
    fn local_runs(&self) -> Result<bool> {
        let storage = self.layout.storage();
        if !storage.try_exists()? {
            return Ok(false);
        }
        match StorageDirectoryLock::acquire(storage) {
            Ok(_) => Ok(false),
            Err(StoreError::DirectoryInUse) => Ok(true),
            Err(error) => Err(error.into()),
        }
    }
    /// The node's API, whether it runs or not.
    pub fn rpc(&self) -> Result<Rpc> {
        let credential = self.credential.clone();
        let credential = credential.unwrap_or_else(|| self.layout.cookie());
        let base = match &self.node {
            Some(url) => url.clone(),
            // Its own record comes first: its port may have been any.
            None => match std::fs::read_to_string(self.layout.rpc_address()) {
                Ok(url) if !url.trim().is_empty() => url.trim().to_owned(),
                _ => {
                    let port = MergedConfig::load(&self.layout.root)?.topology.rpc;
                    format!("http://127.0.0.1:{port}")
                }
            },
        };
        Rpc::new(&base, credential)
    }
    /// The node to ask, or None where the one under the root is stopped.
    pub async fn running(&self) -> Result<Option<Rpc>> {
        if self.node.is_some() {
            return self.rpc().map(Some);
        }
        let until = Instant::now() + PATIENCE;
        let mut said = false;
        loop {
            // Held for a moment by another command, or by a node that ended.
            if !self.local_runs()? {
                return Ok(None);
            }
            // Read again: a node that starts says anew where it is.
            let rpc = self.rpc()?;
            if rpc.health().await.is_some() {
                return Ok(Some(rpc));
            }
            ensure!(
                Instant::now() < until,
                "the node does not answer; see its log"
            );
            if !std::mem::replace(&mut said, true) {
                eprintln!("waiting for the node to answer");
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    pub async fn must_run(&self) -> Result<Rpc> {
        let running = self.running().await?;
        running.context("the node is not running; start it with `lattice up`")
    }
    /// The settings as the node has them, or as its files make them.
    pub async fn config(&self) -> Result<Value> {
        match self.running().await? {
            Some(rpc) => rpc.get("/config").await,
            None => Ok(operator_config::stopped(&MergedConfig::load(
                &self.layout.root,
            )?)),
        }
    }
    /// One layer as it is, None where there is none.
    pub async fn fragment(&self, name: &str) -> Result<Option<Map<String, Value>>> {
        if let Some(rpc) = self.running().await? {
            return Ok(rpc.fragment(name).await?.map(|(object, _)| object));
        }
        let file = match name {
            lattice_node::config::BASE_NAME => self.layout.root.join(FILE_NAME),
            _ => self.fragment_file(name)?,
        };
        read_fragment(name, &file)
    }
    fn fragment_file(&self, name: &str) -> Result<PathBuf> {
        ensure!(
            valid_fragment_name(name),
            "{name} is not a fragment's name: lowercase letters, digits, ., _ and -"
        );
        Ok(self.layout.fragment(name))
    }
    pub async fn put_fragment(&self, name: &str, object: &Map<String, Value>) -> Result<Value> {
        let body = serde_json::to_value(object)?;
        if let Some(rpc) = self.running().await? {
            let path = format!("/config/fragments/{}", segment(name)?);
            return rpc.send(Method::PUT, &path, Some(&body)).await;
        }
        let _lock = self.stopped()?;
        self.save(name, object)
    }
    /// Changes a layer from what it is, given the settings as they are. It
    /// is made again when someone else changed the layer meanwhile.
    pub async fn edit_fragment(
        &self,
        name: &str,
        edit: impl Fn(&mut Map<String, Value>, &Value) -> Result<()>,
    ) -> Result<Value> {
        let Some(rpc) = self.running().await? else {
            let _lock = self.stopped()?;
            let mut object = read_fragment(name, &self.fragment_file(name)?)?.unwrap_or_default();
            let current = MergedConfig::load(&self.layout.root)?;
            edit(&mut object, &operator_config::stopped(&current))?;
            return self.save(name, &object);
        };
        let path = format!("/config/fragments/{}", segment(name)?);
        for _ in 0..5 {
            let current = rpc.get("/config").await?;
            let (mut object, condition) = match rpc.fragment(name).await? {
                Some((object, version)) => (object, ("If-Match", version)),
                None => (Map::new(), ("If-None-Match", "*".to_owned())),
            };
            edit(&mut object, &current)?;
            let body = serde_json::to_value(object)?;
            let answer = rpc
                .exchange(Method::PUT, &path, Some(&body), Some(condition))
                .await?;
            if answer.status != 412 {
                return answer.json(&Method::PUT, &path);
            }
        }
        bail!("{name} kept changing while it was edited; try again")
    }
    /// The caller holds the storage lock.
    fn save(&self, name: &str, object: &Map<String, Value>) -> Result<Value> {
        let file = self.fragment_file(name)?;
        let bytes = serde_json::to_vec_pretty(object)?;
        let layer = Layer::parse(name, &bytes)?;
        let merged = MergedConfig::with(&self.layout.root, name, Some(layer))?;
        // The node reads this one too before it starts.
        if let Some(tokens) = &merged.topology.operator_tokens {
            Tokens::load(&self.layout.root.join(tokens))?;
        }
        write_durably(&file, &bytes)?;
        eprintln!("saved {}; the node reads it when it starts", file.display());
        Ok(operator_config::stopped(&merged))
    }
    /// Whether it was created now, and not before with just this.
    pub async fn create_chain(&self, chain: &Value) -> Result<bool> {
        let answer = match self.running().await? {
            Some(rpc) => rpc.send(Method::POST, "/chains", Some(chain)).await?,
            None => {
                let _lock = self.stopped()?;
                let held =
                    |path: &[String]| Ok(stopped_holds_blocks(&self.layout.storage(), path)?);
                let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
                creation::create(&self.layout, chain, held, i64::try_from(now)?).map_err(
                    |refusal| match refusal {
                        creation::Refusal::Invalid(why)
                        | creation::Refusal::Exists(why)
                        | creation::Refusal::Failed(why) => anyhow::Error::msg(why),
                    },
                )?
            }
        };
        Ok(answer["created"] == true)
    }
}
fn read_fragment(name: &str, file: &Path) -> Result<Option<Map<String, Value>>> {
    match std::fs::read(file) {
        Ok(bytes) => Ok(Some(Layer::parse(name, &bytes)?.object)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| file.display().to_string()),
    }
}

/// A node's API.
pub struct Rpc {
    base: Url,
    credential: PathBuf,
    http: reqwest::Client,
}
pub struct Answer {
    pub status: u16,
    pub version: Option<String>,
    pub bytes: Vec<u8>,
}
impl Answer {
    pub fn body(self, method: &Method, path: &str) -> Result<Vec<u8>> {
        if (200..300).contains(&self.status) {
            return Ok(self.bytes);
        }
        if self.status == 404 && self.bytes.is_empty() {
            bail!("{method} {path}: this node does not have that; it is older than this tool");
        }
        let error = serde_json::from_slice::<Value>(&self.bytes).unwrap_or_default();
        let why = error["error"]["message"].as_str().map(str::to_owned);
        let why = why.unwrap_or_else(|| {
            String::from_utf8_lossy(&self.bytes)
                .chars()
                .take(512)
                .collect()
        });
        bail!("{method} {path}: HTTP {}: {why}", self.status)
    }
    pub fn json(self, method: &Method, path: &str) -> Result<Value> {
        let bytes = self.body(method, path)?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).with_context(|| format!("{method} {path}: not JSON"))
    }
}
impl Rpc {
    pub fn new(base: &str, credential: PathBuf) -> Result<Self> {
        let base = Url::parse(base).context("the node's URL")?;
        ensure!(
            base.username().is_empty()
                && base.password().is_none()
                && base.path() == "/"
                && base.query().is_none()
                && base.fragment().is_none(),
            "the node's URL is a scheme, a host and a port alone"
        );
        ensure!(
            base.scheme() == "https" || (base.scheme() == "http" && is_private(&base)),
            "a token is not sent in the clear over a public network: use https, or a private address"
        );
        let mut http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(120));
        // A proxy the environment names would read the credential.
        if base.scheme() == "http" {
            http = http.no_proxy();
        }
        let http = http.build()?;
        Ok(Self {
            base,
            credential,
            http,
        })
    }
    pub fn url(&self) -> &str {
        self.base.as_str().trim_end_matches('/')
    }
    pub fn credential(&self) -> &Path {
        &self.credential
    }
    /// `target` is a path, with a query if need be.
    pub async fn exchange(
        &self,
        method: Method,
        target: &str,
        body: Option<&Value>,
        header: Option<(&str, String)>,
    ) -> Result<Answer> {
        let url = self.base.join(target)?;
        ensure!(
            target.starts_with('/') && url.origin() == self.base.origin(),
            "{target} is not a path of the node"
        );
        // Read each time: a node that restarts has another cookie.
        let secret = std::fs::read_to_string(&self.credential)
            .with_context(|| format!("credential {}", self.credential.display()))?;
        let secret = authorization(&secret).context("the credential's file is empty")?;
        let mut request = self
            .http
            .request(method, url)
            .header("Authorization", secret);
        if let Some(body) = body {
            request = request.json(body);
        }
        if let Some((name, value)) = header {
            request = request.header(name, value);
        }
        let mut response = request.send().await?;
        let status = response.status().as_u16();
        let version = response.headers().get("ETag");
        let version = version.and_then(|v| v.to_str().ok()).map(str::to_owned);
        let mut bytes = vec![];
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= LARGEST_ANSWER,
                "the answer is over 64 MiB"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(Answer {
            status,
            version,
            bytes,
        })
    }
    pub async fn send(&self, method: Method, target: &str, body: Option<&Value>) -> Result<Value> {
        let answer = self.exchange(method.clone(), target, body, None).await?;
        answer.json(&method, target)
    }
    pub async fn get(&self, target: &str) -> Result<Value> {
        self.send(Method::GET, target, None).await
    }
    pub async fn text(&self, target: &str) -> Result<String> {
        let answer = self.exchange(Method::GET, target, None, None).await?;
        Ok(String::from_utf8_lossy(&answer.body(&Method::GET, target)?).into_owned())
    }
    /// `path` for a chain.
    pub async fn of_chain(&self, path: &str, chain: &str) -> Result<Value> {
        self.get(&scoped(path, chain)).await
    }
    async fn fragment(&self, name: &str) -> Result<Option<(Map<String, Value>, String)>> {
        let path = format!("/config/fragments/{}", segment(name)?);
        let answer = self.exchange(Method::GET, &path, None, None).await?;
        if answer.status == 404 && !answer.bytes.is_empty() {
            return Ok(None);
        }
        let version = answer
            .version
            .clone()
            .context("the fragment has no version")?;
        let object = Layer::parse(name, &answer.body(&Method::GET, &path)?)?.object;
        Ok(Some((object, version)))
    }
    /// The status `/health` answers with, which needs no credential. None
    /// where only a proxy in front of the node answers.
    async fn health(&self) -> Option<u16> {
        let request = self.http.get(self.base.join("/health").ok()?);
        let answer = request.timeout(Duration::from_secs(5)).send().await.ok()?;
        match answer.status().as_u16() {
            502 | 504 => None,
            status @ 500.. => answer.json::<Value>().await.ok().map(|_| status),
            status => Some(status),
        }
    }
    async fn started(&self) -> Option<f64> {
        self.get("/status").await.ok()?["startedAt"].as_f64()
    }
    /// Asks for `/restart` or `/wipe`, and waits for the process after it.
    pub async fn restart(&self, target: &Target, route: &str) -> Result<()> {
        let before = self.started().await;
        self.send(Method::POST, route, Some(&json!({}))).await?;
        let until = Instant::now() + PATIENCE;
        let mut gone = false;
        while Instant::now() < until {
            // It may come back elsewhere.
            if let Ok(rpc) = target.rpc() {
                match (before, rpc.started().await) {
                    (Some(before), Some(now)) if now != before => return Ok(()),
                    (Some(_), _) => {}
                    (None, _) => match rpc.health().await {
                        Some(200..500) if gone => return Ok(()),
                        Some(200..500) => {}
                        _ => gone = true,
                    },
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        bail!(
            "the node did not come back in {} s: it ended to be started again, so run it under something that does (`lattice emit-systemd`, `lattice emit-launchd`)",
            PATIENCE.as_secs()
        )
    }
    /// Asks it to stop, and waits until it has. False where whatever runs
    /// the node started it again.
    pub async fn stop(&self, target: &Target) -> Result<bool> {
        let before = self.started().await;
        self.send(Method::POST, "/stop", Some(&json!({}))).await?;
        let until = Instant::now() + PATIENCE;
        let mut silent = 0;
        while Instant::now() < until {
            // One that is slow to answer runs still.
            let answers = self.health().await.is_some();
            silent = if answers { 0 } else { silent + 1 };
            let gone = match target.node {
                None => !target.local_runs()?,
                Some(_) => silent == 5,
            };
            if gone {
                return Ok(true);
            }
            if answers
                && before.is_some()
                && self.started().await.is_some_and(|now| Some(now) != before)
            {
                return Ok(false);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        bail!("the node was asked to stop, and still runs; see its log")
    }
    /// The next nonce of an account that has nothing waiting.
    pub async fn nonce(&self, address: &str, chain: &str) -> Result<u64> {
        // Never zero from a 404: state that is not held answers so too.
        let path = format!("/api/state/account/{address}");
        let account = self
            .of_chain(&path, chain)
            .await
            .context("the account cannot be read; give --nonce once you know it otherwise")?;
        let nonce = number(&account["nonce"])?;
        let pool = self.of_chain("/api/mempool", chain).await?;
        for cid in pool["transactions"].as_array().into_iter().flatten() {
            let cid = cid.as_str().context("a waiting transaction has no CID")?;
            let path = scoped(&format!("/api/transaction/{}", segment(cid)?), chain);
            let answer = self.exchange(Method::GET, &path, None, None).await?;
            // Mined or dropped since.
            if answer.status == 404 {
                continue;
            }
            let entry = answer.json(&Method::GET, &path)?;
            ensure!(
                entry["signers"][0] != address,
                "the signer has a transaction waiting at nonce {}; wait until it is mined, or replace it with --nonce and a higher --fee",
                entry["nonce"]
            );
        }
        Ok(nonce)
    }
    pub async fn fee(&self, chain: &str) -> Result<u64> {
        let fee = number(&self.of_chain("/api/fees", chain).await?["minRelayFee"])?;
        ensure!(
            fee <= HIGHEST_FEE,
            "the node asks a fee of {fee}; to pay that, give it with --fee"
        );
        Ok(fee)
    }
}
/// One name or CID as a part of a path.
pub fn segment(name: &str) -> Result<String> {
    ensure!(!["", ".", ".."].contains(&name), "{name:?} is not a name");
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_~.".contains(&b);
    let coded = name.bytes().map(|b| match plain(b) {
        true => char::from(b).to_string(),
        false => format!("%{b:02X}"),
    });
    Ok(coded.collect())
}
/// `path` with the chain it is for, where that is not Nexus.
pub fn scoped(path: &str, chain: &str) -> String {
    if chain == lattice_node::config::NEXUS {
        return path.into();
    }
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("chainPath", chain)
        .finish();
    let join = if path.contains('?') { '&' } else { '?' };
    format!("{path}{join}{query}")
}
/// A number, which may be written as text.
fn number(value: &Value) -> Result<u64> {
    let read = value.as_u64().or_else(|| value.as_str()?.parse().ok());
    read.with_context(|| format!("{value} is not a number"))
}
