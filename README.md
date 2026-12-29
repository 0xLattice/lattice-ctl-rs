# lattice-ctl-rs

`lattice`: the command that runs a Lattice host, operates its node, and signs
transactions. It is the Rust counterpart of Swift's `lattice`, and reads the
same files. `lattice COMMAND --help` describes every option.

```sh
cargo build --release --locked
lattice --root ~/lattice init
lattice --root ~/lattice up
```

`up` becomes the node, in the foreground: `lattice-node` is looked for beside
`lattice`, then in `/usr/local/bin`, or named with `--node-binary`. It exits 0
once stopped, 75 to be started again (`restart`, `wipe`), and 78 when its
settings are wrong. Something has to start it again after a 75:

```sh
lattice --root /var/lib/lattice emit-systemd
lattice --root ~/lattice emit-launchd
```

Both only print; nothing is installed.

## Which node

A command is for the node under `--root` (by default this directory). It asks
the node's own API, with the cookie under the root. Where that node does not
run, `config`, `apply`, `child create`, `child host`, `child unhost` and `wipe`
change its files instead, under its storage lock, and it reads them when it
starts. `status`, `config get`, `down` and `mine` work without it too; the
other commands need it to run.

`--node URL --token-file FILE` is for a node on another machine: its operator
listener (`operatorListen`), and a token from `lattice tokens create`. A token
is sent over plain HTTP only to this machine or a private address, never by a
proxy the environment names. A name over plain HTTP is refused, since it may
be anywhere: give the address, or use https.

## Operating it

| Command | |
| --- | --- |
| `status [--json]` | each hosted chain, what it waits for, and what waits for a restart |
| `config get [KEY]`, `set KEY=VALUE…`, `unset KEY…` | the settings; changes go to `config.d/operator.json` |
| `apply -f FILE --fragment NAME` | replaces `config.d/NAME.json` |
| `logs [--tail N] [--miner]` | recent lines |
| `tokens list`, `create NAME --role admin\|read`, `revoke NAME` | access for other machines |
| `pins list`, `add CID [--fetch]`, `remove CID` | content the node keeps for you |
| `child create`, `host`, `unhost PATH` | child chains; hosting applies at once |
| `down`, `restart`, `wipe` | each waits until it is done |
| `policy cid FILE [--entry]` | how a chain's spec names a WASM policy module |
| `rpc PATH [--method M] [--body FILE]` | anything else the API has |

The settings are described in the node's `docs/CONFIGURATION.md`.

## Mining

The miner is a process of its own, and a client of the node. Its settings are
`miner.json` in the root, or `--config FILE`; they are read again each round.

```json
{"worker": "cpu", "workers": 1, "recipients": {"Nexus": "ADDRESS"}}
```

Also `batchSize`, `minWork`, `minBlockIntervalSeconds`,
`templateTimeoutSeconds` (at most 60) and `roundDeadlineMultiplier`. A chain
without a recipient has its rewards burned, so a key that is not known is
refused. A `mine` object in an older `lattice.json` is copied to `miner.json`
once.

`mine run [--once]` mines in the foreground, `mine start` and `mine stop` in
the background (not on Windows), and `mine status` says whether it runs.

## Keys and transactions

`key generate --out FILE` makes a wallet key file only its owner can read, and
never overwrites one. With `--type slh-dsa-sha2-128s` the key is hash-based
(FIPS 205): its security rests on SHA-256 alone, its signatures are 7,856 bytes,
so a transaction takes more block space, and signing takes longer. The file says
which kind it holds. `tx` signs with `--key FILE`: `send`, `deposit`,
`receipt`, `withdraw` and `commit-child`. The nonce and the fee are asked of
the node, unless `--nonce` and `--fee` give them; it is refused to pick a nonce
while the signer has a transaction waiting, and to pay more than 1000 because
the node says so. `--dry-run` prints what would be
sent. The answer has to be for the very transaction that was signed.

`child commit PATH --key FILE` builds a child's next block and pays the
parent's miners to carry it, until it is weighed. What was signed is kept in
`run/`, so that one cut short goes on with the same transaction. A miner that
hosts the child itself carries its own block of it instead. After ten commits
in one run it stops.

## Checks

```sh
cargo test --locked
python3 tools/host-integration.py
```

The second runs the real tool and real nodes on this machine: a host from
`init` to `wipe`, a node started again by its manager, a token from elsewhere,
child chains, mining, and a commit resumed across a restart.
`tools/swift-interop.py DIRECTORY` does the same beside a Swift node and tool.
