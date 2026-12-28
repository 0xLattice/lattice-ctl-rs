# Source and scope

Ported from the Swift node's `LatticeCtl` and `LatticeCtlCore`, 7.1.1. The
commands, the files of a root and the node's API are the same.

Missing: SLH-DSA wallet keys. `key generate` makes ed25519 keys alone, and an
SLH-DSA key file from the Swift tool does not sign here.

What differs:

- `lattice up` on Windows waits for the node and ends with its exit code; there
  a process cannot become another. `mine start`, `mine stop`, `emit-systemd` and
  `emit-launchd` are not there.
- `tx` for a node under `--root` signs only for chains that node hosts.
- An older `mine` object in `lattice.json` is copied to `miner.json` once.
- `--node` takes a scheme, a host and a port: no path, and no name over plain
  HTTP.
- The Swift miner does not see this one's lock or record: stop this one before
  that is started on the same root. This one sees the Swift one and refuses.
- A fee over 1000 that the node names is not paid without `--fee`, and
  `child commit` signs at most ten commits in a run.
- A relative `worker` in `miner.json` is under the root, and `"recipients":
  null` is refused.
- Key files are checked to be their owner's alone when they are read.

Not covered by the checks here: the Swift tool or node against this one, Windows and Linux beyond the platform builds,
systemd and launchd running what is printed, and a real proxy in front of the
operator listener.
