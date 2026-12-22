If task is for Plan.md is implemented, after complete implementation delete that file. strictly no comments in code, don't hold back in ui logic, styling, and implementation logic

## Product focus

The GPUI client in `crates/ui` is the only interface. It builds for the browser (`crates/web`, wasm through Trunk, served by `jackketchd` over TCP and opened with `jack-ketch web`) and for the desktop (`crates/desktop`, `jack-ketch-desktop`). Build web-first; every UI change must work in both builds.

Everything is Rust: no Go, Svelte or hand-written HTML beyond `crates/web/index.html`. Project configs are TOML.

## Target CLI UX

- `jack-ketch` -> prints the command help.
- `jack-ketch web` -> prints the http link to the web interface and opens the browser.

## Conventions

- Run everything through the Nix dev shell: `nix develop -c cargo ...`.
- Use the latest stable version of every crate and tool when adding or updating one.
- `unsafe` is forbidden workspace-wide; clippy must stay clean on native, `x86_64-pc-windows-gnu` and `wasm32-unknown-unknown`.
- Tests isolate `HOME` and the XDG directories; never touch a real daemon, agent config or autostart entry from a test.

## Checks

```
nix develop -c cargo fmt --all --check
nix develop -c cargo clippy --workspace --all-targets -- -D warnings
nix develop -c cargo test --workspace
nix develop -c cargo clippy --workspace --exclude jk-web --all-targets --target x86_64-pc-windows-gnu -- -D warnings
nix develop -c cargo clippy -p jk-web -p jk-client -p jk-ui --target wasm32-unknown-unknown -- -D warnings
nix develop -c cargo test --workspace --exclude jk-web --exclude jk-desktop --exclude jk-ui --target x86_64-pc-windows-gnu
```

Windows tests run under the host's `wine` through the dev shell's runner (clean environment, `WINEPREFIX` defaults to `~/.cache/jack-ketch/wine`). On real Windows add `-- --include-ignored` to run the ConPTY test.
