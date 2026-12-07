# Patchfolio

[简体中文](README.md) · **English**

Patchfolio is a desktop Git client for Linux, Windows and macOS. In one workspace you can review the commit graph and file diffs, stage partial changes, and switch between several repositories and their linked worktrees.

![Patchfolio demo workspace showing a multi-repository commit graph and a side-by-side diff](screenshots/0.1.0/history-diff.png)

[0.1.0 screenshots](screenshots/0.1.0/) · [Screenshot index (browse locally)](screenshots/index.html)

## Features

- Filter commit history, compare two revisions, and view side-by-side or unified diffs per file.
- Stage by file, hunk or line; commit or amend; manage branches, tags, remotes and worktrees.
- Resolve Git conflicts, manage stashes and in-app shelves, and import or export patches.
- Browse workspace files, edit UTF-8 text, see the current line's Git author avatar, name and timestamp, search and replace, and preview Markdown.
- Use the interface in Simplified Chinese or English, with keyboard navigation, screen reader support, and light and dark themes.

Commit author avatars load from GitHub or Gravatar. For Gravatar, Patchfolio sends only a SHA-256 hash computed locally, never the original email address. If no image is available, Patchfolio shows the author's initials.

## Install

Patchfolio needs Git 2.43 or newer. Once a version is published, pick the installer that matches your system and CPU architecture on the repository's GitHub Releases page.

- **Linux x86_64 and ARM64** — AppImage, DEB, RPM and `.pkg.tar.zst`. Packages built on GitHub require glibc 2.39 or newer. Make the AppImage executable and run it. Install commands for the other formats are in the [packaging and acceptance guide](specs/archive/001-patchfolio/quickstart.md#github-release-草稿) (written in Chinese).
- **Windows x64 and ARM64** — `.exe` and `.msi` installers, or a portable ZIP that you extract and run as `patchfolio.exe`.
- **macOS Apple Silicon** — DMG, PKG, and a ZIP containing `Patchfolio.app`. Open the DMG or unzip the ZIP and move `Patchfolio.app` to Applications, or run the PKG installer.

## Run from source

Install [Rustup](https://rustup.rs/) and Git 2.43 or newer. Rustup picks the toolchain from [rust-toolchain.toml](rust-toolchain.toml).

- **Linux** supports x86_64 and ARM64 under Wayland or X11. Building needs the `libxkbcommon-x11` development package. The remaining Ubuntu 24.04 build dependencies are listed in the [release workflow](.github/workflows/release.yml).
- **Windows** supports x64 and ARM64. Install the Visual Studio Build Tools with the C++ desktop workload and the Windows SDK, and use the MSVC toolchain for your architecture.
- **macOS** supports Apple Silicon. Install the Xcode Command Line Tools.

From the repository root:

```sh
git --version
cargo run --locked
```

Build a release binary with `cargo build --release --locked`. How to produce the native installers is described in the [packaging and acceptance guide](specs/archive/001-patchfolio/quickstart.md#github-release-草稿) (Chinese).

## Contributing

Please read the [contributing guide](CONTRIBUTING.en.md) before filing an issue or sending a change. To report a security problem, follow [SECURITY.md](SECURITY.md) instead of opening a public issue. Product scope and engineering structure are described in [PRODUCT.md](PRODUCT.md) and [PROJECT_STRUCTURE.md](PROJECT_STRUCTURE.md), which are currently written in Chinese.

## License

Patchfolio's own code is licensed under the [Apache License 2.0](LICENSE). Third-party source code and packaging resources in this repository keep their own licenses; see the [third-party notices](THIRD_PARTY_NOTICES.md) for sources and full texts.
