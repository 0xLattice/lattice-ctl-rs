# Source and scope

Ported from the Swift node's `LatticeCtl` and `LatticeCtlCore`, 7.1.1. The
commands, the files of a root and the node's API are the same, so either tool
operates either node.

What differs:

- `lattice up` on Windows waits for the node and ends with its exit code; there
  a process cannot become another. `mine start` and `mine stop` are not there.
- `tx` for a node under `--root` signs only for chains that node hosts.
- An older `mine` object in `lattice.json` is copied to `miner.json` once.
- Key files are checked to be their owner's alone when they are read.

Not covered by the checks here: Windows and Linux beyond the platform builds,
systemd and launchd running what is printed, and a real proxy in front of the
operator listener.
