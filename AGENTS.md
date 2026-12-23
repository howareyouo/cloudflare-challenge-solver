# AGENTS.md — cloudflare-challenge-solver

Rust library (`research_cf`) plus three Windows-facing binaries:
`cf-solve` (CLI), `cf-sites` (suite runner) and `cf-serve` (local HTTP
service used by image-getter).

## Building Windows binaries

Build through GitHub CI, not locally. `.github/workflows/windows.yml` runs
`cargo build --release --bins` on `windows-latest` (full MSVC + Windows SDK)
and uploads the three exes as the `cf-solve-windows-x64` artifact:

```bash
gh workflow run windows.yml --ref <branch>
gh run list --workflow windows.yml --limit 3      # find the run id
gh run watch <run-id>
gh run download <run-id> -n cf-solve-windows-x64 -D <dir>
```

Put the downloaded `cf-*.exe` in `target/release/` (the path the README
documents, e.g. `target/release/cf-serve.exe --port 8791`).

Do not attempt a local `cargo build --release --bins` on this machine: the
default toolchain is `stable-x86_64-pc-windows-gnu`, while the prebuilt V8
archive (`rusty_v8_release_x86_64-pc-windows-msvc.lib.gz`, cached under
`G:\.devtools\v8-cache`) and its bindings are MSVC builds, so MinGW ld fails
on missing MSVC runtime symbols (`__security_cookie`, type_info vtables). The
installed `stable-x86_64-pc-windows-msvc` toolchain has no MSVC linker or
Windows SDK here (`cl.exe` / `link.exe` / `kernel32.lib` are absent), so CI
is the only working path for the exes. `cargo check` / `cargo metadata` work
locally for syntax and type checks.
