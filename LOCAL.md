# The `local` branch

This branch is not for pull requests. It is upstream `main` plus the fix
branches waiting to become upstream PRs, rebuilt from scratch by
`just rebuild-local`, so its history is rewritten on every rebuild. This file
is added by that rebuild; it is not part of any fix branch.

## Install on another computer

Needs a Rust toolchain (`rustup`, or your package manager's `cargo`).

```sh
cargo install --locked --git https://github.com/blackdaemon/duodiff --branch local
duodiff --check    # prints "duodiff version <X.Y.Z> is ready"
```

The binary lands in `~/.cargo/bin/duodiff`; make sure that directory is on
your `PATH`.

## Update

1. On the development computer: `just rebuild-local`, then
   `git push --force-with-lease origin local`.
2. On this computer, run the install command again. Add `--force` if cargo
   says the version is already installed: the version number does not change
   when only the branch does.

## Remove

```sh
cargo uninstall duodiff
```
