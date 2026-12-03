# Contributing

[简体中文](CONTRIBUTING.md) · **English**

You are welcome to write in English or Chinese in issues and pull requests. Internal design documents (`PRODUCT.md`, `DESIGN.md`, `PROJECT_STRUCTURE.md`, `specs/`) and `AGENTS.md` are currently written in Chinese.

## Reporting problems

Include the Patchfolio and Git versions, your operating system, steps to reproduce, the actual result and the expected result. On Linux, say whether you use Wayland or X11. If several repositories or worktrees are involved, reproduce the problem with temporary repositories, and remove credentials and private paths before attaching logs, patches or screenshots.

Do not report security vulnerabilities in a public issue. See [SECURITY.md](SECURITY.md).

## Verifying changes

Set up the toolchain as described in the [README](README.en.md#run-from-source). Then run these checks from the repository root. CI runs the same checks on every push and pull request.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Git integration tests use the [shared temporary-repository fixture](tests/support/mod.rs). When you change Git or file-writing behavior, verify the files, refs or worktrees that are actually affected, and cover external changes and failure paths. For interface changes, check keyboard operation, focus, both Simplified Chinese and English strings (in `locales/ui.yml`), and narrow-window layout. See [PROJECT_STRUCTURE.md](PROJECT_STRUCTURE.md) for project structure and naming conventions.

## Submitting changes

Use a short type prefix as in the project history, for example `fix:`, `feat:` or `docs:`. A pull request should explain its purpose, the verification you did, and the platforms you tested on. Link the related issue if there is one, and attach screenshots for visible interface changes.
