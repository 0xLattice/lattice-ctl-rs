# Source and scope

Ported from the Swift node's `LatticeCtl` and `LatticeCtlCore`, 7.1.1. The
commands, the files of a root and the node's API are the same.

What differs:

- `lattice up` on Windows waits for the node and ends with its exit code; there
  a process cannot become another. `mine start`, `mine stop`, `emit-systemd` and
  `emit-launchd` are not there.
- `tx` for a node under `--root` signs only for chains that node hosts.
- An older `mine` object in `lattice.json` is copied to `miner.json` once.
- `--node` takes a scheme, a host and a port: no path, and no name over plain
  HTTP.
- The Swift miner does not see this one's lock or record: stop this one before
  that is started on the same root. This one refuses to start beside a Swift
  miner that `mine start` began or that is in the middle of a round; one in the
  foreground, between two rounds, it cannot see.
- A fee over 1000 that the node names is not paid without `--fee`, and
  `child commit` signs at most ten commits in a run.
- A relative `worker` in `miner.json` is under the root, and `"recipients":
  null` is refused.
- Key files are checked to be their owner's alone when they are read.

- `key generate`, `init`, `identity`, `tx`, `tokens list`, `pins list` and the
  mining and `child commit` commands print JSON where Swift prints sentences.
- A wrong command line ends with 2, not 64; an existing key file with 1, not 64.
- `tx` without `--chain` is for Nexus; Swift asks for it.
- `run/mine.pid` holds JSON. `workers` is at most 1024.
- `child commit` keeps what it signed in `run/` under `--root`, which is the
  current directory unless given, for a `--node` elsewhere too.
- `minRelayFee=5.0` is refused; write `5`.
- With a token that may not read `/config`, `status` lists the running chains
  alone.

`tools/swift-interop.py` runs a Swift node and tool with these: keys of both
kinds, payments and settings, each way. Not covered: Windows and Linux beyond the
platform builds, systemd and launchd running what is printed, and a real proxy in
front of the operator listener.
