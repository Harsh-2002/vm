# integration/CLAUDE.md

Manual integration tests for `vm`. (Formerly `test/`; renamed to avoid
confusion with Cargo's `tests/` directory.)

These tests **must be run on a real KVM-capable host with QEMU installed**.
The unit tests in `tests/` cover pure logic without a live hypervisor.

## When to run them

- After installing `vm` on a new host (validates host setup).
- After upgrading `qemu` or the kernel on an existing host.
- Before relying on a new distro entry in the registry.
- After any non-trivial change to create/delete/clone/export/import.

## What's here

```
integration/
├── CLAUDE.md            this file
├── README.md            short user-facing version
├── run-all.sh           orchestrator: runs every test, summarises
├── 01-doctor.sh         host dependency check passes
├── 02-init.sh           `vm init --yes` writes config.yml + dirs
├── 03-create-debian.sh  create + boot + ssh + rm on debian:13
├── 04-create-alpine.sh  same on alpine:3.25 (UEFI path)
├── 05-self-contained.sh prove the VM disk has NO backing file
├── 06-credentials.sh    explicit -u/-p required and persisted
├── 07-completions.sh    completions valid for bash/zsh/fish
└── lib.sh               shared helpers
```

## Conventions

- Every test VM is named `vmtest-<NN>-<purpose>` and cleaned via trap EXIT.
- Tests skip cleanly (exit 77) when KVM or required firmware is unavailable.
  VM tests use the default `user` network mode (no bridge needed); parsing
  `vm ssh-cmd` handles both user-mode loopback forwards and bridge mode.
- No libvirt dependency: `vm doctor` checks QEMU, qemu-img, KVM, firmware.
- Don't hardcode IPs; resolve SSH via `vm ssh-cmd` (`wait_for_ssh`).
- Don't leave VMs behind on failure.
