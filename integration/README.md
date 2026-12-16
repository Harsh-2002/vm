# vm integration tests

Manual tests that exercise the real `vm` binary against a live KVM/QEMU host.

Run on any KVM-capable Linux host as root:

```bash
sudo ./run-all.sh
```

Or individual tests:

```bash
sudo ./01-doctor.sh
sudo ./03-create-debian.sh
```

VM-creating scripts use names like `vmtest-*` and clean them up on exit
(even on failure); host-only checks (doctor/init/completions) finish quickly.
Full boot tests can take a few minutes because they actually boot guests. They
use the default `user` network mode, so no Linux bridge is required to run
this suite; bridge networking can be smoke-tested separately by creating a
bridge and passing `--network bridge --bridge <name>`.

See `CLAUDE.md` for the design and contribution rules.
