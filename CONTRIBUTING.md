# Contributing

Thank you for your interest in contributing to vibe!

## Development Setup

The development toolchain is provided by a Nix flake dev shell. Enter it with:

```bash
nix develop
```

Or, with [direnv](https://direnv.net/), allow the included `.envrc` once and the
shell loads automatically on `cd`:

```bash
direnv allow
```

## Running vibe in Development

vibe is a Rust binary. Run it directly with cargo:

```bash
just run -- start feat/my-feature
just run -- clean
```

Build a release binary (the artifact that ships) with:

```bash
just build   # -> rust/target/release/vibe
```

Note: `vibe start` outputs shell commands for directory navigation, so wrap it
in `eval "$(vibe start ...)"` when you want it to change the current directory.

## Available Tasks

`just` is the entrypoint for every task. Run it with no arguments to list the
recipes with their descriptions:

```bash
just

# Run all checks (the same set CI runs)
just check

# Individual checks
just fmt-check      # Check TS-script formatting (oxfmt)
just lint           # Run linter (oxlint) on the TS scripts
just check-rust     # Rust: cargo fmt --check + clippy -D warnings + workspace tests
just test-npm       # npm launcher-shim + release-script tests
just test-e2e       # Build and run E2E tests against the Rust debug binary
just check-docs     # Docs package checks

# Auto-fix formatting
just fmt            # TS scripts (oxfmt)
just fmt-rust       # Rust (cargo fmt)
```

The recipes wrap the `package.json` scripts, which remain the implementation
and are what CI invokes. Use `just` locally so there is one name per task to
remember; reach for `pnpm run` directly only when adding or debugging a recipe.

## Running CI Checks Locally

Before pushing, run the same checks that CI will run:

```bash
just check
```

This runs:

1. Format check (`just fmt-check`)
2. Linter (`just lint`)
3. i18n check (`just check-i18n`)
4. Rust checks (`just check-rust`)
5. License checks (`just check-licenses`)
6. npm shim / release-script tests (`just test-npm`)
7. E2E tests (`just test-e2e`)
8. Docs checks (`just check-docs`)

## Release Process

### Branching Model

This project follows GitHub Flow: `main` is the only long-lived branch.

- `main` - The single long-lived branch. Every PR targets it.
- Topic branches - Short-lived, branched from `main`, deleted when merged.

A release is a tag on `main` created by the Release workflow, not a branch.

See [AGENTS.md](./AGENTS.md) for detailed branching workflow.

### Releasing a New Version

1. **Bump the version on a release branch:**

   ```bash
   git checkout main
   git pull origin main
   git checkout -b release/vX.Y.Z

   # Bump every manifest from .bmp.yml, the single source of truth
   just bmp -M              # -M major, -m minor, -p patch

   git commit -am "chore: release vX.Y.Z"
   git push -u origin release/vX.Y.Z
   gh pr create --base main --title "chore: release vX.Y.Z"
   ```

2. **Merge the release PR:**

   `main` is protected, so the bump lands through the PR like any other change.
   Merging it also triggers the full CI matrix on the push to `main`; let that
   finish before releasing, since it is what validates Linux, Windows and the
   packaged artifacts.

3. **Run the Release workflow:**

   Do **not** create the tag or the GitHub release by hand. The Release
   workflow builds the binaries first and only then creates and publishes the
   GitHub Release with every asset attached — the tag is created at publish
   time, pointing at the exact commit that was built. This is the order
   Immutable Releases requires (a published release's tag and assets are
   frozen, so nothing can be added afterwards).

   ```bash
   gh workflow run release.yml --ref main

   # Optionally pass hand-written release notes (empty = auto-generated):
   #   gh workflow run release.yml --ref main -F notes=@notes.md
   # Rehearse without publishing (builds, verifies a draft, deletes it):
   #   gh workflow run release.yml --ref main -f dry_run=true

   # Watch it finish, then confirm the release is published. Wait (max ~3 min)
   # for the fresh (not yet completed) run so a stale earlier run is never
   # watched.
   tries=0
   until RUN_ID=$(gh run list --workflow=release.yml --limit 1 \
     --json databaseId,status --jq '.[0] | select(.status != "completed") | .databaseId') \
     && [ -n "$RUN_ID" ]; do
     tries=$((tries + 1))
     [ "$tries" -lt 60 ] || { echo "error: no new release.yml run appeared" >&2; exit 1; }
     sleep 3
   done
   gh run watch "$RUN_ID" --exit-status
   gh release view vX.X.X
   ```

   The workflow reads the version from `package.json` on main. npm publishing
   (`publish-npm.yml`) follows automatically once the Release workflow has
   published the release; a re-run of either workflow is safe (idempotency guards skip
   what is already published). To heal a failure after the release is
   published (e.g. in homebrew-formula), re-run the **original** run — either "Re-run failed jobs"
   or "Re-run all jobs" now resumes against the published release instead of
   skipping the pipeline green. Do not dispatch a fresh run to recover: the
   workflow refuses one whose commit differs from the one the release targets.
   Re-run promptly, as homebrew-formula skips with a warning once a newer
   release has superseded this one.

   A run that never published cannot be resurrected later: `prepare` refuses
   any version older than the newest existing release, because publishing it
   would move the latest release, the Homebrew tap and the npm `latest`
   dist-tag backwards. Dispatch a fresh release for the current version
   instead. Should an older version still reach npm (a repair publish), it
   lands under the `previous` dist-tag rather than `latest`.

4. **Update Nix binary hashes, if needed:**

   The default Nix package builds from source. The prebuilt binary fast path
   (`#binary`) needs `flake.nix` hashes that match the final GitHub Release
   assets, so update those hashes only after the release workflow uploads the
   assets.

   ```fish
   set -l version X.X.X
   mkdir -p artifacts
   gh release download "v$version" --pattern 'vibe-*' --dir artifacts

   for file in darwin-arm64 darwin-x64 linux-arm64 linux-x64
     set -l sri (nix hash file --type sha256 --sri "artifacts/vibe-$file")
     printf "%s %s\n" "$file" "$sri"
   end
   ```

   Copy the SRI hashes into the matching `platforms.*.hash` entries in
   `flake.nix`, then verify and open a PR against `main`:

   ```fish
   nix build .#binary; and ./result/bin/vibe --help
   git checkout -b chore/update-nix-binary-hashes-vX.X.X
   git add flake.nix
   git commit -m "chore: update Nix binary hashes for X.X.X"
   git push -u origin chore/update-nix-binary-hashes-vX.X.X
   gh pr create --base main --title "chore: update Nix binary hashes for X.X.X" --body "Updates flake.nix binary hashes for vX.X.X release assets."
   ```

   Do not update `flake.lock` as part of the release. Update `nixpkgs` in a
   separate maintenance PR when needed.

### Automated Release Tasks

When the Release workflow is dispatched, GitHub Actions automatically:

1. Builds binaries for each platform (plus `.deb` packages)
2. Audits the shipped Rust dependencies with `cargo audit`. A known
   vulnerability stops the run before anything is published
3. Creates and publishes the GitHub Release with all assets attached
   (the tag is created at publish time)
4. Renders the Homebrew formulas (pushing them to the tap is a manual step, see
   [Homebrew Formula Update](#homebrew-formula-update))
5. Publishes the npm packages (`publish-npm.yml`, via `workflow_run`)

### Homebrew Formula Update

The Release workflow renders the formulas and attaches them to the run as the
`homebrew-formula` artifact. It does not push them: no token for the tap is
stored in this repository. Push them from a local checkout, with your own git
login (`ghq get kexi/homebrew-tap` creates the checkout if it is missing):

```bash
TAP=$(ghq list -p --exact kexi/homebrew-tap)
git -C "$TAP" switch main && git -C "$TAP" pull --ff-only
gh run download <release-run-id> -R kexi/vibe -n homebrew-formula -D /tmp/homebrew-formula-X.X.X
cp "/tmp/homebrew-formula-X.X.X/vibe@X.X.X.rb" "$TAP/Formula/"
# vibe.rb is what `brew install vibe` uses: replace it only with the latest release
[ "$(gh release view -R kexi/vibe --json tagName --jq .tagName)" = "vX.X.X" ] &&
  cp "/tmp/homebrew-formula-X.X.X/vibe.rb" "$TAP/Formula/"
git -C "$TAP" diff   # vibe.rb: only the version, the URLs and the hashes change
git -C "$TAP" add Formula
git -C "$TAP" commit -m "Update vibe to X.X.X"
git -C "$TAP" push origin main
```

npm does not wait for this step.

### Creating a Release

```bash
gh workflow run release.yml --ref main
```

Never `git tag` or `gh release create` by hand — the workflow creates the tag
when it publishes the release (see "Releasing a New Version" above).

## CLI Guidelines

This project follows [GNU Coding Standards](https://www.gnu.org/prep/standards/) for command-line interface design:

- Support `--help` and `--version` options
- Use long options with `--` prefix (e.g., `--verbose`)
- Use short options with `-` prefix (e.g., `-v`)

## License

vibe is released under the MIT License (see [LICENSE](LICENSE)). By submitting a
contribution, you agree that it is licensed under the same terms as the project
itself — inbound license equals outbound license. No separate CLA is required.

Releases up to and including v2.x were published under Apache-2.0; MIT applies
from v3.0.0 onward (see [#553](https://github.com/kexi/vibe/issues/553)).

## Security Guidelines

When contributing to vibe, please keep these security considerations in mind:

### Input Validation

- Always validate user inputs, especially file paths and branch names
- Use `validate_path()` from `rust/crates/vibe-core/src/path_validation.rs` (also re-wrapped in `rust/crates/vibe-copy/src/copy/types.rs`) for path validation
- Check for null bytes, newlines, and shell command substitution patterns

### External Command Execution

- Use `std::process::Command` with argument arrays, not shell strings, to prevent injection
- Never pass untrusted input directly to shell commands
- The `run_hooks()` function in `rust/crates/vibe-hooks/src/hooks.rs` executes user-defined commands - this is intentional, but the trust mechanism must be respected

### Trust Mechanism

- The trust system (`rust/crates/vibe-config/src/settings_io.rs`) uses SHA-256 hashes to verify configuration file integrity
- Trust is repository-based (identified by remote URL or repo root)
- Always require explicit user consent before executing hook commands from untrusted sources

### File Operations

- Use atomic file operations (temp file + rename) for settings to prevent corruption
- Validate paths before copy operations to prevent directory traversal
- The `TOCTOU` (time-of-check to time-of-use) race condition is addressed in `verify_trust_and_read()` (`rust/crates/vibe-config/src/settings_io.rs`) - this function reads the file content and verifies its hash atomically, preventing attackers from modifying the file between the check and use

### Reporting Security Issues

If you discover a security vulnerability, please report it by creating a private security advisory on GitHub rather than opening a public issue.
