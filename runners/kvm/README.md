# runtara-runner-kvm

A [runtara](https://github.com/runtarahq/runtara) runner that runs each
workflow in a KVM virtual machine of its own. Its sandbox is built here:
`shim` starts `launch`, which runs `runtime.elf` and the workflow
in the VM.

| | What it is |
|---|---|
| `src/` | The runner, and its root helper |
| `shim/` | `shim`, one per run: starts its VM, relays its calls to the run channel, reports how it ended |
| `vmm/` | `launch`, the VMM: runs the guest in a KVM VM with no kernel, answering its system calls |
| `guest/` | `runtime.elf`, the guest runtime: runs the compiled workflow, a WASI command, in the VM |
| `compile/` | `compile`: checks a workflow's component and compiles it for the guest runtime |
| `engine/` | What `compile` and the guest runtime must agree on: Wasmtime's configuration, its host interfaces, its limits |

The sandbox comes from [Fenders](https://github.com/runtarahq/fenders),
cut to what this runner runs (`NOTICE`).

- **One VM per run,** with its memory held by the cgroup scope it starts in,
  and the VMM confined (seccomp, Landlock).
- **The launch credential never reaches the VM or the shim.** Each shim is
  given a run channel of the runner's: an HTTPS endpoint on loopback, under
  a CA made at start, with a credential minted for that run alone. The
  runner relays the guest's workflow API calls to the run's real channel
  with the launch's credential, keeps the guest's standard error, and turns
  the shim's report into how the run ended. Guests have no network of their
  own: the shim takes no network field, the guest runtime reaches nothing but
  its host origin, `launch` gives it no socket and no file, and the VMM's
  confinement (and, under the helper, its cgroup) allows it none. The shim
  reads only its VM's cgroup, its memory is bounded by a cgroup of its own,
  and under the helper the kernel lets it connect to its run channel and
  nowhere else.
- **Workflows are compiled once per tenant,** by `compile`,
  and kept per tenant and per `compile`, in the runner's own state
  (0700; it runs with umask 077). What is held for a tenant goes when
  the runner stops serving it. `compile` confines itself before it reads a
  component: no path and no network once its two files are open, no new
  privileges, its memory, processor time and output bounded.
- **runtara's executor protocol:** it listens for placements, or asks for
  them (`RUNTARA_EXECUTOR_PULL=true`), and serves only the tenants its
  servers' placement groups give it.

## A uid of each run's own

It never runs as root. A small helper does what needs root, and nothing else:
`runtara-runner-kvm-helper` starts each run's `shim` as root, and the
shim drops to a uid of that run's own. So a guest that escaped both its VM
and the VMM's confinement would hold a uid that owns nothing: not the
runner's, and not another run's.

The runner never names what root acts on:
- **the uid** is the helper's pick, from its range
  (`RUNTARA_RUNNER_KVM_HELPER_UIDS`);
- **the sandbox** is the helper's own, root-owned;
- **the compiled workflow** comes as an open descriptor, copied into the
  run's own directory, readable by that uid alone;
- **the spec** is written by the helper, from the run, its channel (HTTPS on
  loopback only) and the guest's sizing, which may carry no network of its
  own;
- **stops** reach only units the helper started, through a pidfd.

The helper serves one runner user (`SO_PEERCRED`), on a socket only that user
can open, and the runner refuses to start unless the helper's sandbox is its
own. `deploy/runtara-runner-kvm-helper.service` is a unit for it.

**Rootless,** without the helper, every run's shim is the runner's own user,
in the cgroup subtree systemd delegates to it. The VM and the VMM's
confinement are the same, but every run shares one uid. That suits a host
whose runs all belong to one owner (dev, CI, a single tenant), and must be
asked for by name: `RUNTARA_RUNNER_KVM_ROOTLESS=true`.

## Run it

Linux x86-64 with `/dev/kvm` (the runner's user in the `kvm` group), cgroup
v2, Landlock (ABI 6) and libseccomp; with the helper running (above), or,
rootless, a systemd user manager for the runner's user
(`loginctl enable-linger`).

```sh
RUNTARA_EXECUTOR_SERVER_URL=https://runtara:7444 \
RUNTARA_EXECUTOR_TLS_DIR=/etc/runtara-runner/tls \
RUNTARA_EXECUTOR_STATE_DIR=/var/lib/runtara-runner \
RUNTARA_RUNNER_KVM_SANDBOX=/opt/runtara-runner-kvm/sandbox \
RUNTARA_RUNNER_KVM_HELPER_SOCKET=/run/runtara-runner-kvm/helper.sock \
    runtara-runner-kvm
```

It takes every runtara runner's settings (`RUNTARA_EXECUTOR_*`, as in
runtarahq/runtara-runner-process), and:

| Variable | Meaning |
|---|---|
| `RUNTARA_EXECUTOR_STATE_DIR` | Where compiled workflows are kept |
| `RUNTARA_RUNNER_KVM_SANDBOX` | The sandbox: `shim`, `launch`, `runtime.elf`, `compile`, and `SHA256SUMS` naming each, which is required and checked. The directory and its files are root's or the runner's, writable by no one else |
| `RUNTARA_RUNNER_KVM_MIN_FREE_MIB` | Free space a workflow is fetched and compiled with (default 2048). Short of it, a run is refused as lost, and its server places it again elsewhere |
| `RUNTARA_RUNNER_KVM_HELPER_SOCKET` | The helper's socket: each run a uid of its own |
| `RUNTARA_RUNNER_KVM_ROOTLESS` | `true`, without a helper: every run as the runner's own user |

The sandbox is the release's `sandbox/`, or what `scripts/build-sandbox.sh`
builds. Under the helper it is root's, and not writable by others.

At start it checks `/dev/kvm`, the sandbox, and the helper's sandbox (or,
rootless, the systemd user manager). Shims a runner before it left running
are stopped: by the helper when it starts, or, rootless, by the runner, which
also stops its own on stopping.

A dry run runs as any run: it is the artifact a real run runs, and the
server answers its agent calls from their mocks over the workflow API, which
the runner relays as it relays every call.

## Install

Ready to run on Linux x86-64 (glibc 2.35 or newer: Ubuntu 22.04+, Debian 12+), no
compile needed:
- every push to main: `runtara-runner-kvm-<commit12>.tar.gz` on the rolling `dev`
  pre-release;
- a release `vX.Y.Z`: `runtara-runner-kvm-X.Y.Z.tar.gz`, a build of main
  promoted unchanged (by Runtara Cloud's Promote workflow); a tag builds nothing.

Each has its `.sha256` and holds the runner, its helper and the helper's
systemd unit, and the sandbox (`sandbox/`), with `SHA256SUMS`.

```sh
gh release download dev -R runtarahq/runtara-runner-kvm -p 'runtara-runner-kvm-*.tar.gz*'
sha256sum --check runtara-runner-kvm-*.tar.gz.sha256
tar -xzf runtara-runner-kvm-*.tar.gz
sudo install -d -m 0755 /opt/runtara-runner-kvm/sandbox
sudo install -m 0755 runtara-runner-kvm-*/sandbox/* /opt/runtara-runner-kvm/sandbox/
```

## Build and test

```sh
cargo build --release
cargo test --workspace
scripts/build-sandbox.sh SANDBOX_DIR
e2e/test_with_runtara.sh RUNTARA_CHECKOUT SANDBOX_DIR
```

The sandbox builds on Linux x86-64, with the musl target
(`rustup target add x86_64-unknown-linux-musl`) and a C compiler. The last
runs runtara's own executor suites with this runner in the executor's place,
on a host as above.

## License

The runner (`src/`): AGPL-3.0-or-later, as runtara. The sandbox (`shim/`,
`vmm/`, `guest/`, `compile/`, `engine/`): Apache-2.0, as Fenders, which it
comes from (`NOTICE`, `LICENSE-APACHE`).
