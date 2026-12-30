# vibe

A super fast CLI tool for easy Git Worktree management.

[日本語](README.ja.md) | [简体中文](README.zh.md)

## Documentation

📚 Full documentation is available at [vibe.kexi.dev](https://vibe.kexi.dev)

## Usage

| Command                            | Description                                                                       |
| ---------------------------------- | --------------------------------------------------------------------------------- |
| `vibe start <branch> [options]`    | Create a worktree with a new or existing branch (idempotent)                      |
| `vibe scratch [options]`           | Create a worktree with an auto-generated `scratch/<timestamp>` branch             |
| `vibe jump <branch> [options]`     | Jump to an existing worktree by branch name (supports partial and fuzzy matching) |
| `vibe list [options]`              | List worktrees with base branch, age and status (`--json` for scripts)            |
| `vibe rename <new-name> [options]` | Rename the current worktree's branch and directory                                |
| `vibe clean [options]`             | Delete current worktree and return to main (prompts if uncommitted changes exist) |
| `vibe home`                        | Return to main worktree without removing current                                  |
| `vibe trust`                       | Trust `.vibe.toml` and `.vibe.local.toml` files                                   |
| `vibe untrust`                     | Untrust `.vibe.toml` and `.vibe.local.toml` files                                 |
| `vibe verify`                      | Verify trust status and hash history                                              |
| `vibe config`                      | Show current settings                                                             |
| `vibe upgrade [options]`           | Check for updates and show upgrade instructions                                   |
| `vibe doctor`                      | Check the environment for a stale nushell/PowerShell shell wrapper                |

### Examples

```bash
# Create a worktree with a new branch
vibe start feat/new-feature

# Use an existing branch (or re-run if worktree already exists)
vibe start feat/existing-branch

# Create a worktree from a specific base branch
vibe start feat/new-feature --base main

# Jump to an existing worktree (exact, partial, or fuzzy match)
vibe jump feat/new-feature
vibe jump login
vibe jump feli  # fuzzy matches "feat/login"

# Create a scratch worktree without picking a name (auto: scratch/<timestamp>)
vibe scratch

# Promote the current scratch to a real name
vibe rename my-feature

# After work is done, delete the worktree
vibe clean

# Return to main worktree without removing current
vibe home
```

### Interactive Prompts

`vibe start` handles the following situations:

- **When a branch is already in use by another worktree**: Confirms whether to navigate to the existing worktree
- **When the same worktree already exists**: Automatically re-uses it (idempotent)
- **When a directory exists with a different branch**: You can choose from the following options
  - Overwrite (delete and recreate)
  - Reuse (use existing directory)
  - Cancel

```bash
# Example when branch is already in use
$ vibe start feat/new-feature
Branch 'feat/new-feature' is already in use by worktree '/path/to/repo-feat-new-feature'.
Navigate to the existing worktree? (Y/n)
```

### Base Branch Option

The `--base` option specifies the starting point for a new branch:

- **New branch**: Creates the branch from the specified base (branch, tag, or commit)
- **Existing branch**: The `--base` option is ignored with a warning
- **Invalid base**: Exits with an error if the specified ref doesn't exist

By default, `--base` does **not** set up upstream tracking. Use `--track` to explicitly set the upstream:

```bash
# No upstream tracking (default)
vibe start feat/new-feature --base origin/develop

# With upstream tracking
vibe start feat/new-feature --base origin/develop --track
```

### Cleanup Behavior

`vibe clean` uses a fast removal strategy that moves the worktree directory instead of deleting it synchronously:

- **macOS**: Items are moved to the system Trash via Finder (can be recovered if needed)
- **Linux**: Items are moved to XDG Trash (recoverable from file manager)
- **Windows**: Items are moved to the Recycle Bin (can be recovered if needed)

This approach allows `vibe clean` to complete instantly regardless of worktree size.

### Global Options

| Option            | Description                   |
| ----------------- | ----------------------------- |
| `-h`, `--help`    | Show help message             |
| `-v`, `--version` | Show version information      |
| `-V`, `--verbose` | Show detailed output          |
| `-q`, `--quiet`   | Suppress non-essential output |

### Command Options

#### Start Options

| Option             | Description                                                                          |
| ------------------ | ------------------------------------------------------------------------------------ |
| `--base <ref>`     | Base branch/commit for new branch                                                    |
| `--track`          | Set upstream tracking when using `--base`                                            |
| `--no-hooks`       | Skip pre-start and post-start hooks                                                  |
| `--no-copy`        | Skip copying files and directories                                                   |
| `--copy-untracked` | Also copy untracked files that are not ignored                                       |
| `--copy-modified`  | Also copy tracked files with unstaged changes                                        |
| `-n`, `--dry-run`  | Show what would be executed without making changes                                   |
| `-f`, `--force`    | Skip prompts: navigate to existing branch worktree or overwrite conflicting worktree |

#### Clean Options

| Option            | Description                                   |
| ----------------- | --------------------------------------------- |
| `-f`, `--force`   | Skip confirmation prompts                     |
| `--delete-branch` | Delete the branch after removing the worktree |
| `--keep-branch`   | Keep the branch after removing the worktree   |

#### Upgrade Options

| Option    | Description                                            |
| --------- | ------------------------------------------------------ |
| `--check` | Check for updates without showing upgrade instructions |

## Installation

### Homebrew (macOS)

```bash
brew install kexi/tap/vibe
```

### npm (Node.js 18+)

```bash
# Global install
npm install -g @kexi/vibe

# Or run directly with npx
npx @kexi/vibe start feat/my-feature
```

> Note: The npm package is a thin launcher that runs the native `vibe` binary for your platform (installed automatically as a per-platform `optionalDependency`, e.g. `@kexi/vibe-darwin-arm64`). Optimized Copy-on-Write file cloning on macOS (APFS) and Linux (Btrfs/XFS) is built directly into that binary.

### Bun (1.2.0+)

```bash
# Global install
bun add -g @kexi/vibe

# Or run directly with bunx
bunx @kexi/vibe start feat/my-feature
```

> Note: Bun uses the same npm package as Node.js — it launches the native `vibe` binary for your platform.

### mise

Add to your `.mise.toml`:

```toml
[plugins]
vibe = "https://github.com/kexi/mise-vibe"

[tools]
vibe = "latest"
```

Then run:

```bash
mise install
```

#### Shell setup with mise hooks

If you use [`mise activate`](https://mise.jdx.dev/getting-started.html#activate-mise),
add `[hooks]` to skip [manual shell setup](#setup):

```toml
[hooks]
enter = 'eval "$(vibe shell-setup)"'
```

### Nix

```bash
# Run directly (ephemeral)
nix run github:kexi/vibe -- start feat/my-feature

# Install persistently
nix profile install github:kexi/vibe
```

> Note: The Nix package installs pre-built binaries from GitHub Releases, verified with SHA-256 hashes.

### Linux

> **Note**: WSL2 users can use the Linux installation methods below based on their distribution.

#### Ubuntu/Debian (.deb package)

```bash
# x64
curl -LO https://github.com/kexi/vibe/releases/latest/download/vibe_amd64.deb
sudo apt install ./vibe_amd64.deb

# ARM64
curl -LO https://github.com/kexi/vibe/releases/latest/download/vibe_arm64.deb
sudo apt install ./vibe_arm64.deb

# Uninstall
sudo apt remove vibe
```

#### Other Linux distributions

```bash
# x64
curl -L https://github.com/kexi/vibe/releases/latest/download/vibe-linux-x64 -o vibe
chmod +x vibe
sudo mv vibe /usr/local/bin/

# ARM64
curl -L https://github.com/kexi/vibe/releases/latest/download/vibe-linux-arm64 -o vibe
chmod +x vibe
sudo mv vibe /usr/local/bin/
```

### Windows

Windows (x64) is supported. Install via npm — the `@kexi/vibe` launcher pulls in
the `@kexi/vibe-win32-x64` binary package for your platform:

```bash
npm install -g @kexi/vibe
```

> [!NOTE]
> Copy-on-Write cloning is not available on Windows; vibe falls back to a
> standard file copy when creating worktrees. Everything else works the same as
> on Linux and macOS. You can also run vibe under
> [WSL2](https://learn.microsoft.com/windows/wsl/) with the Linux instructions
> above (useful for Copy-on-Write on a Btrfs volume), or build from source with
> the Rust toolchain (see [Manual Build](#manual-build)).

### Manual Build

```bash
cargo build --manifest-path rust/Cargo.toml -p vibe --release
# binary at: rust/target/release/vibe
```

## Setup

Add the following to your shell configuration:

<details>
<summary>Zsh (.zshrc)</summary>

```bash
vibe() { eval "$(command vibe "$@")" }
```

</details>

<details>
<summary>Bash (.bashrc)</summary>

```bash
vibe() { eval "$(command vibe "$@")"; }
```

</details>

<details>
<summary>Fish (~/.config/fish/config.fish)</summary>

```fish
function vibe
    eval (command vibe $argv)
end
```

</details>

<details>
<summary>Nushell (~/.config/nushell/config.nu)</summary>

```nu
def --env --wrapped vibe [...args] {
    let out = (^vibe --eval-dialect nu ...$args)
    for line in ($out | lines) {
        if ($line | str starts-with "__VIBE_CD__") {
            cd ($line | str replace "__VIBE_CD__" "")
        } else {
            print $line
        }
    }
}
```

Requires vibe 2.2.0 or later and nushell 0.83 or later. Replace any older `nu -c`
snippet you pasted before — it never actually changed your directory and rejected any
command carrying a flag. Keep both `--wrapped` (so flags reach `...args`) and `for`
(nushell discards environment changes made inside an `each` closure).

</details>

<details>
<summary>PowerShell ($PROFILE)</summary>

```powershell
function vibe { $out = & vibe.exe --eval-dialect powershell @args; if ($out) { Invoke-Expression ($out -join "`n") } }
```

Requires vibe 2.2.0 or later. Replace any older `Invoke-Expression (& vibe.exe $args)`
snippet you pasted before — it mishandled paths containing a single quote and threw
an error when vibe produced no output.

</details>

## Configuration

### .vibe.toml

Place a `.vibe.toml` file in the repository root to automatically run tasks on
`vibe start`. This file is typically committed to git and shared with the team.

```toml
# Copy files and directories from origin repository to worktree
[copy]
files = [".env"]
dirs = ["node_modules", ".cache"]

# Commands to run after worktree creation
[hooks]
pre_start = ["echo 'Preparing worktree...'"]
post_start = [
  "pnpm install",
  "pnpm db:migrate"
]
pre_clean = ["git stash"]
post_clean = ["echo 'Cleanup complete'"]
```

Trust registration is required on first use with `vibe trust`.

#### Glob Patterns in Copy Configuration

The `files` array supports glob patterns for flexible file selection:

```toml
[copy]
files = [
  "*.env",              # All .env files in root
  "**/*.json",          # All JSON files recursively
  "config/*.txt",       # All .txt files in config/
  ".env.production"     # Exact paths still work
]
```

**Supported patterns:**

- `*` - Matches any characters except `/`
- `**` - Matches any characters including `/` (recursive)
- `?` - Matches any single character
- `[abc]` - Matches any character in brackets

**Notes:**

- Directory structure is preserved when copying matched files
- Recursive patterns (`**/*`) may be slower in large repositories
  - Use specific patterns when possible (e.g., `config/**/*.json` instead of `**/*.json`)
  - Pattern expansion happens once during worktree creation, not on every command

#### Directory Copy Configuration

The `dirs` array copies entire directories recursively:

```toml
[copy]
dirs = [
  "node_modules",      # Exact directory path
  ".cache",            # Hidden directories
  "packages/*"         # Glob pattern for multiple directories
]
```

**Notes:**

- Directories are fully copied (not incrementally synced)
- Glob patterns work the same as file patterns
- Large directories like `node_modules` may take time to copy

#### Copy Performance Optimization

Vibe automatically selects the best copy strategy based on your system:

| Strategy    | When Used                        | Platform |
| ----------- | -------------------------------- | -------- |
| Clone (CoW) | Native clonefile() on APFS       | macOS    |
| Native      | Directory copy, CoW on Btrfs/XFS | Linux    |
| Standard    | File copy, or fallback           | All      |

**How it works:**

- **File copy**: Always uses native `copyFile()` for best single-file performance
- **Directory copy**: Automatically uses the fastest available method:
  - On macOS with APFS: Uses the native `clonefile()` syscall (built into the binary) for instant CoW cloning
  - On Linux: Copies on several threads, sharing data blocks (CoW) on Btrfs/XFS
  - Falls back to a standard copy if that method fails, for example on a macOS volume that is not APFS

**Benefits:**

- Copy-on-Write is extremely fast as it only copies metadata, not actual data
- No configuration needed - the best strategy is auto-detected
- Automatic fallback ensures copying always works

#### Prewarm

With `prewarm` turned on, vibe clones the `dirs` in the background after each `vibe start`, so the next one only has to move the finished clone into place (macOS and Linux). It is a personal setting, so it goes into `~/.config/vibe/settings.json` and applies to all your repositories:

```json
{
  "version": 3,
  "copy": {
    "prewarm": true
  }
}
```

To decide differently for one repository, set `prewarm` under `[copy]` in its `.vibe.local.toml`. For requirements and disk usage, see the [`settings.json` reference](https://vibe.kexi.dev/configuration/settings/#prewarm-); for all other `[copy]` options, see the [`.vibe.toml` reference](https://vibe.kexi.dev/configuration/vibe-toml/).

### Worktree Path Configuration

Customize the worktree directory path using an external script:

```toml
[worktree]
path_script = "~/.config/vibe/worktree-path.sh"
```

The script receives these environment variables and should output an absolute path:

| Variable                | Description                       | Example            |
| ----------------------- | --------------------------------- | ------------------ |
| `VIBE_REPO_NAME`        | Repository name                   | `my-project`       |
| `VIBE_BRANCH_NAME`      | Branch name                       | `feat/new-feature` |
| `VIBE_SANITIZED_BRANCH` | Sanitized branch name (`/` → `-`) | `feat-new-feature` |
| `VIBE_REPO_ROOT`        | Repository root path              | `/path/to/repo`    |

**Example script:**

```bash
#!/bin/bash
echo "${HOME}/worktrees/${VIBE_REPO_NAME}-${VIBE_SANITIZED_BRANCH}"
```

### Editor Support (JSON Schema)

Vibe provides JSON Schema for `settings.json` with autocompletion and validation. The `$schema` property is **automatically added** when vibe saves the settings file. Most modern editors (VS Code, IntelliJ, etc.) will automatically provide autocompletion.

For manual VS Code configuration, see the [settings.json documentation](https://vibe.kexi.dev/configuration/settings/#json-schema).

### Security: Hash Verification

Vibe automatically verifies the integrity of `.vibe.toml` and `.vibe.local.toml` files using SHA-256 hashes. This prevents unauthorized modifications to configuration files.

#### How it works

- When you run `vibe trust`, Vibe calculates and stores the SHA-256 hash of the configuration files
- When you run `vibe start`, Vibe verifies the file hasn't been modified by checking the hash
- If the hash doesn't match, Vibe exits with an error and asks you to run `vibe trust` again

#### Skip hash check (for development)

You can disable hash verification in your settings file (`~/.config/vibe/settings.json`):

**Global setting:**

```json
{
  "version": 3,
  "skipHashCheck": true,
  "permissions": { "allow": [], "deny": [] }
}
```

**Per-file setting:**

```json
{
  "version": 3,
  "permissions": {
    "allow": [
      {
        "repoId": {
          "remoteUrl": "github.com/user/repo",
          "repoRoot": "/path/to/repo"
        },
        "relativePath": ".vibe.toml",
        "hashes": ["abc123..."],
        "skipHashCheck": true
      }
    ],
    "deny": []
  }
}
```

> **Note**: Version 3 uses repository-based trust identification. Settings are automatically migrated from v2 to v3 on first load. Trust is shared across all worktrees of the same repository.

#### Branch switching

Vibe stores multiple hashes per file (up to 100), so you can switch between branches without needing to re-trust files (as long as you've trusted each branch's version at least once).

#### Security Considerations

The trust mechanism verifies that configuration files haven't been modified since you trusted them. However, please note:

- **Trust is a declaration of intent**: When you run `vibe trust`, you are declaring that you have reviewed and approved the configuration files, including any hook commands they contain.
- **Hooks execute arbitrary commands**: Commands defined in `hooks.pre_start`, `hooks.post_start`, etc. are executed in your shell. Vibe does not sandbox or restrict what these commands can do.
- **Review before trusting**: Always review `.vibe.toml` and `.vibe.local.toml` files before running `vibe trust`, especially in repositories you don't control.
- **Hash verification is not malware protection**: The hash check only detects changes to files you've already trusted. It does not evaluate whether the commands themselves are safe.

### .vibe.local.toml

Create a `.vibe.local.toml` file for local-only configuration overrides that
won't be committed to git (automatically gitignored). This is useful for
developer-specific settings.

```toml
# Override or extend shared hooks with local commands
[hooks]
post_start_prepend = ["echo 'Local setup starting'"]
post_start_append = ["npm run dev"]

# Override files to copy
[copy]
files = [".env.local", ".secrets"]
```

### Configuration Merging

Array fields support these forms:

- **Complete override**: Use the field name directly (e.g., `post_start = [...]`)
- **Prepend items**: Use `_prepend` suffix (e.g., `post_start_prepend = [...]`)
- **Append items**: Use `_append` suffix (e.g., `post_start_append = [...]`)

`_prepend` / `_append` are not limited to `.vibe.local.toml`. Within a single file
(including a repository that has only `.vibe.toml`) the effective array is
`prepend + field + append`:

```toml
# .vibe.toml only — no .vibe.local.toml
[copy]
files = [".env"]
files_append = [".env.local"]

# Result: [".env", ".env.local"]
```

Each file is resolved that way first; only then is `.vibe.local.toml` merged over the
shared file's effective array — a local field replaces it, and a local
`_prepend` / `_append` wraps it.

> [!IMPORTANT]
> Older versions parsed these fields in the positions above but ignored them. A config
> file trusted back then keeps working, but if it actually uses one of the newly
> effective positions, vibe asks you to review it and run `vibe trust` once before it
> takes effect.

**Example:**

```toml
# .vibe.toml (shared)
[hooks]
post_start = ["npm install", "npm run build"]

# .vibe.local.toml (local)
[hooks]
post_start_prepend = ["echo 'local setup'"]
post_start_append = ["npm run dev"]

# Result: ["echo 'local setup'", "npm install", "npm run build", "npm run dev"]
```

### Available Hooks

| Hook         | When                                          | Environment Variables Available          |
| ------------ | --------------------------------------------- | ---------------------------------------- |
| `pre_start`  | After worktree creation, before copying       | `VIBE_WORKTREE_PATH`, `VIBE_ORIGIN_PATH` |
| `post_start` | After copying                                 | `VIBE_WORKTREE_PATH`, `VIBE_ORIGIN_PATH` |
| `pre_clean`  | Before worktree removal (in current worktree) | `VIBE_WORKTREE_PATH`, `VIBE_ORIGIN_PATH` |
| `post_clean` | After worktree removal (in main repository)   | `VIBE_WORKTREE_PATH`, `VIBE_ORIGIN_PATH` |

**Note**: `post_clean` hooks are appended to the removal command with `&&`, executing in the main repository directory after the `git worktree remove` command completes.

### Hook Output Behavior

Vibe displays a real-time progress tree during hook execution to show task status. Hook output is handled differently depending on the context:

- **When progress display is active**: Hook stdout is suppressed to keep the progress tree clean and avoid visual clutter. Only the progress tree is shown.
- **When progress display is not active**: Hook stdout is written to stderr (to avoid interfering with shell wrapper `eval`).
- **Failed hooks**: stderr output is ALWAYS shown regardless of progress display, to help with debugging.

Example progress display:

```
✶ Setting up worktree feature/new-ui…
┗ ☒ Pre-start hooks
   ┗ ☒ npm install
     ☒ cargo build --release
  ⠋ Copying files
   ┗ ⠋ .env.local
     ⠋ node_modules/
```

Markers:

| Marker | Meaning                                                  |
| ------ | -------------------------------------------------------- |
| `⠋`    | Pending or running (the spinner animates once it starts) |
| `☒`    | Completed successfully                                   |
| `✗`    | Failed (red); the reason follows as `(failed: …)`        |
| `⊘`    | Abandoned (dim) — still pending when the run ended       |

A phase line (the outer `┗`) reports no result of its own; it aggregates the
tasks below it. It shows `⊘` if any task was still pending, otherwise `✗` with
`(failed: N task(s) failed)` if any task failed, otherwise `☒`.

**Note**: Progress display auto-disables in non-TTY environments (e.g., CI/CD), and hook output will be shown normally.

### Environment Variables

The following environment variables are available in all hook commands:

| Variable             | Description                              |
| -------------------- | ---------------------------------------- |
| `VIBE_WORKTREE_PATH` | Absolute path to the created worktree    |
| `VIBE_ORIGIN_PATH`   | Absolute path to the original repository |

## Security

Vibe follows security best practices for CLI tools:

- **Shell injection prevention**: The `cd` lines printed for the shell wrapper to `eval` are single-quote escaped (`rust/crates/vibe-shell/src/shell.rs`) to prevent command injection through crafted directory names. For the full protocol, see [The stdout Eval Contract](docs/specifications/eval-contract.md)
- **No shell string execution**: Subprocesses are spawned via `std::process::Command` with argument arrays, never shell strings, so there is no shell interpretation of arguments
- **Configuration trust mechanism**: SHA-256 hash verification for `.vibe.toml` and `.vibe.local.toml` files
- **Path validation**: All user-supplied paths are validated before use

For the full security checklist, see [docs/SECURITY_CHECKLIST.md](docs/SECURITY_CHECKLIST.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup and guidelines.

## License

MIT — see [LICENSE](./LICENSE).

Releases up to and including v2.x were published under Apache-2.0.
The MIT license applies from v3.0.0 onward (see [#553](https://github.com/kexi/vibe/issues/553)).
