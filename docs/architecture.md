> 🇯🇵 [日本語版](./architecture.ja.md) | 🇨🇳 [简体中文](./architecture.zh.md)

# Architecture Overview

> **Historical note:** The TypeScript runtime abstraction (Deno/Node.js) and the `@kexi/vibe-native` N-API module described here were removed in Phase 6 of the Rust port. vibe is now a single Rust binary; the worktree logic lives in `rust/crates/vibe-commands` and the native CoW implementation in `rust/crates/vibe-native` (statically linked). This document is retained as design history.

This document describes the architecture of the Vibe CLI tool.

## Runtime Abstraction Layer

In the TypeScript-era implementation, Vibe supported multiple JavaScript runtimes (Deno and Node.js) through a runtime abstraction layer. The current implementation is a single Rust binary and does not support Deno.

```mermaid
flowchart TD
    subgraph Application
        A[CLI Commands] --> B[AppContext]
        B --> C[Runtime Interface]
    end

    subgraph "Runtime Implementations"
        C --> D[Deno Runtime]
        C --> E[Node.js Runtime]
    end

    subgraph "Native Modules"
        D --> F["@kexi/vibe-native (N-API)"]
        E --> F
    end

    subgraph "Platform Operations"
        F --> H[clonefile/FICLONE]
        F --> I[Trash Operations]
    end
```

### Key Components

| Component         | Description                                                        |
| ----------------- | ------------------------------------------------------------------ |
| CLI Commands      | User-facing commands (start, clean, trust, etc.)                   |
| AppContext        | Dependency injection container for runtime, config, and settings   |
| Runtime Interface | Abstract interface for filesystem, process, environment operations |
| Deno Runtime      | Deno APIs implementation with N-API native module support          |
| Node.js Runtime   | Node.js APIs implementation with N-API native module support       |
| @kexi/vibe-native | Shared N-API module for Copy-on-Write and trash operations         |

## Copy Strategy

Vibe uses different strategies for copying files and directories based on platform capabilities.

```mermaid
flowchart TD
    A[CopyService] --> B{detectCapabilities}
    B --> C{CoW Supported?}
    C -->|Yes| D[NativeCloneStrategy]
    C -->|No| E{rsync available?}
    E -->|Yes| F[RsyncStrategy]
    E -->|No| G[StandardStrategy]

    D --> H[clonefile / FICLONE]
    F --> I[rsync -a]
    G --> J[recursive copy]
```

### Strategy Selection

| Strategy            | Platform                         | Description                           |
| ------------------- | -------------------------------- | ------------------------------------- |
| NativeCloneStrategy | macOS (APFS), Linux (Btrfs, XFS) | Uses Copy-on-Write for instant copies |
| RsyncStrategy       | Unix-like                        | Uses rsync for efficient copying      |
| StandardStrategy    | All                              | Recursive file-by-file copy           |

## Clean Strategy

Vibe provides fast directory removal with trash support.

```mermaid
flowchart TD
    A[fast_remove_directory] --> B{Native Trash Available?}
    B -->|Yes| C[Native Trash Module]
    B -->|No| D{macOS?}

    C --> E[XDG Trash / Finder Trash]

    D -->|Yes| F[AppleScript Fallback]
    D -->|No| G{Same Filesystem?}

    F --> E

    G -->|Yes| H[Rename to /tmp]
    G -->|No| I[Rename to Parent Dir]

    H --> J[Background Delete]
    I --> J
```

### Trash Handling

| Method                  | Platform                | Description                                 |
| ----------------------- | ----------------------- | ------------------------------------------- |
| Native Trash            | Rust binary             | Uses the trash crate                        |
| AppleScript             | Rust binary on macOS    | Fallback using Finder via osascript         |
| /tmp + Background       | Linux (no desktop)      | Moves to /tmp and deletes in background     |
| Parent Dir + Background | Cross-device            | Same filesystem fallback for network mounts |

## Context and Dependency Injection

Vibe uses a simple dependency injection pattern through AppContext.

```mermaid
flowchart LR
    subgraph AppContext
        R[Runtime]
        C[Config]
        S[Settings]
    end

    subgraph Commands
        START[start]
        CLEAN[clean]
        TRUST[trust]
    end

    AppContext --> START
    AppContext --> CLEAN
    AppContext --> TRUST
```

### Benefits

1. **Testability**: Commands can be tested with mock contexts
2. **Flexibility**: Runtime can be swapped without changing command logic
3. **Configuration**: Settings and config are accessible throughout the application

## Shell Wrapper Architecture

The current, normative statement of this protocol is [The stdout Eval Contract](specifications/eval-contract.md).

Vibe uses a shell wrapper pattern to enable directory changes after command execution.

### UNIX Process Model Constraint

In UNIX-like operating systems, a child process cannot modify the environment (including the current working directory) of its parent process. This is a fundamental security and process isolation feature of the operating system.

```mermaid
flowchart TB
    subgraph Shell["Shell (Parent Process)"]
        CWD["Current Directory: /projects/myapp"]
    end
    subgraph Vibe["vibe start (Child Process)"]
        Create["Create worktree"]
        Output["Output: cd '/path/to/worktree'"]
    end
    Shell -->|spawn| Vibe
    Vibe -.->|cannot modify directly| CWD
    Output -->|eval in shell context| CWD
```

### How Vibe Solves This

1. The `vibe start` command creates a worktree and outputs a shell command (e.g., `cd '/path/to/worktree'`)
2. The shell wrapper function captures this output
3. The wrapper evaluates the output in the parent shell's context
4. This allows the directory change to take effect in the user's shell

### Shell Function Setup

Users add the following function to their shell configuration file (`~/.bashrc` or `~/.zshrc`):

```bash
# Add to ~/.bashrc or ~/.zshrc
vibe() { eval "$(command vibe "$@")"; }
```

This defines a shell function that wraps the `vibe` command and evaluates its output when appropriate.

For developers working on Vibe itself, run the binary directly from the Cargo workspace:

```bash
cargo run --manifest-path rust/Cargo.toml -p vibe -- <command>
```

### Similar Tools Using This Pattern

Other tools that need to modify the parent shell's environment use similar patterns:

| Tool   | Purpose                                  |
| ------ | ---------------------------------------- |
| nvm    | Node.js version manager - modifies PATH  |
| rbenv  | Ruby version manager - modifies PATH     |
| direnv | Directory-specific environment variables |
| pyenv  | Python version manager - modifies PATH   |
