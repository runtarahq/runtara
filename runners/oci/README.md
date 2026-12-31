# runtara-runner-oci

A [runtara](https://github.com/runtarahq/runtara) runner that runs each
workflow in an OCI container of its own, started by `runc` or by gVisor's
`runsc`.

Each run's container holds `runtara-run` alone:
- a read-only root, with the host's libraries bound in read-only;
- new PID, IPC, UTS, mount, cgroup and network namespaces. The network
  namespace has no interface but loopback, so the guest's only way out is the
  socket its workflow API calls go over, which the runner relays to the run
  channel with the launch's credential;
- an unprivileged user, no capabilities, no new privileges;
- a cgroup of its own: memory held to the guest's linear memory plus 256 MiB,
  and a PID limit, enforced by the kernel.

Inside, `runtara-run` sandboxes itself as it does in a process of its own:
seccomp, and Landlock where the kernel has it. Under `runsc`, gVisor's
user-space kernel lies beneath all of that.

The runner speaks runtara's executor protocol: it listens for placements, or
asks for them (`RUNTARA_EXECUTOR_PULL=true`), serves only the tenants its
server's placement groups give it, and keeps each run's guest output after the
run.

## Run it

Run as root, it starts containers as root. Run as any other user, it starts
rootless ones (`runc` only): each in a user namespace of its own, where the
guest's root is the runner's own unprivileged user, with its cgroup in the
subtree systemd delegates to that user. Either way, give it a host that runs
nothing else. It needs `runtara-run` from the same runtara revision
(`RUNTARA_EXECUTOR_RUN_BIN`, default beside it), an OCI runtime, cgroup v2,
and Landlock for `runc`.

```sh
RUNTARA_EXECUTOR_SERVER_URL=https://runtara:7444 \
RUNTARA_EXECUTOR_TLS_DIR=/etc/runtara-runner/tls \
RUNTARA_EXECUTOR_STATE_DIR=/var/lib/runtara-runner \
RUNTARA_RUNNER_OCI_RUNTIME=runsc \
    runtara-runner-oci
```

It takes runtara-executor's settings (`RUNTARA_EXECUTOR_*`, as in
runtarahq/runtara-runner-process), and:

| Variable | Meaning |
|---|---|
| `RUNTARA_RUNNER_OCI_RUNTIME` | `runc` (default) or `runsc` |
| `RUNTARA_RUNNER_OCI_RUNTIME_BIN` | The runtime to start (default: its name, on `PATH`) |

At start it checks that the sandbox holds on the host (where workflows are
compiled) and inside a container (where they run), and removes containers a
runner before it left behind. On stopping it removes its containers.

## Install

Ready to run on Linux x86-64 (glibc 2.35 or newer: Ubuntu 22.04+, Debian 12+), no
compile needed:
- every push to main: `runtara-runner-oci-<commit12>.tar.gz` on the rolling `dev`
  pre-release;
- every tag `vX.Y.Z`: the release `vX.Y.Z`, `runtara-runner-oci-X.Y.Z.tar.gz`.

Each has its `.sha256` and holds
the runner and the `runtara-run` it places in each container, built from the same runtara, with
`SHA256SUMS`.

```sh
gh release download dev -R runtarahq/runtara-runner-oci -p 'runtara-runner-oci-*.tar.gz*'
sha256sum --check runtara-runner-oci-*.tar.gz.sha256
tar -xzf runtara-runner-oci-*.tar.gz
```

## Build

```sh
cargo build --release
```

runtara is pinned by commit in `revisions.env` and `Cargo.toml`.

## Test

`e2e/test_with_runtara.sh RUNTARA_CHECKOUT` runs runtara's own executor suites
with this runner in the executor's place, rootless as the user running it, on
Linux with `runc` and cgroup v2 delegation.

`RUNTARA_RUNNER_OCI_TEST=1 cargo test` also starts real containers the
runner's way (`runc`, rootless unless root):
- one that takes more memory than it is held to is killed by the kernel;
- one beside it goes on;
- the same program held to more lives;
- a container has no network interface but loopback.

## License

AGPL-3.0-or-later, as runtara.
