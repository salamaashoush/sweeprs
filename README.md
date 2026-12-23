```

   _______ _      __ ___  ___  ____  _____
  / ___/ | | /| / // _ \/ _ \/ __ \/ ___/
 (__  )| |/ |/ // __/  __/ /_/ / /
/____/ |__/|__/ \___/\___/ .___/_/
                         /_/
```

# sweeprs

Fast disk cleanup TUI and CLI written in Rust. Supports macOS, Linux and Windows.

Scans your system for reclaimable disk space across 23 categories,
presents results in an interactive terminal UI or structured CLI output, and cleans up
safely with dry-run by default.

---

## Features

- **Interactive TUI** -- tree-based browser with real-time scan progress, search/filter, and clipboard support
- **23 scan categories** -- caches, build artifacts, dependencies, Docker, Homebrew, simulators, AI tools, LLM models, cloud CLIs, and more
- **Safety levels** -- entries classified as Safe, Caution, or Danger. Danger is what has no other copy, and only goes with `--all`
- **Multi-category clean** -- clean multiple categories in one command: `sweeprs clean cache build deps --force`
- **Default clean categories** -- configure which categories to clean by default so `sweeprs clean --force` does the right thing
- **Glob filtering** -- `--filter` and `--exclude` patterns to narrow results by path
- **Size filtering** -- `--min-size` to focus on large items
- **Global excludes** -- paths to never touch, in the CLI, the TUI and the monitor alike. An excluded path protects what is in it and any directory that contains it
- **Temp and agent scratch** -- looks inside `/tmp`, `$TMPDIR` and coding agents' scratch directories, so one running session does not hide the builds it left behind yesterday
- **Leaves running programs alone** -- a cache in use loses its idle parts and keeps the ones a program has open; toolchains, projects and temp directories in use stay whole
- **Readable output** -- each category lists its largest items with the rest summed into one line, columns fit the terminal width, and colour only goes to a terminal (`NO_COLOR` is honoured)
- **Parallel scanning** -- rayon-powered concurrent rule execution; run `sweeprs scan` with `SWEEPRS_PROFILE=1` to print per-rule timings, slowest first
- **Platform optimized** -- uses native OS primitives for fast scanning on each platform
- **What grew** -- every scan is compared with a week ago, or with any moment you name (`sweeprs scan --since 3d`); in the TUI, `s` puts what grew first
- **Whose it is** -- `--by project`, `--by agent` and `--by session` divide any listing or clean by owner; worktrees count towards their repository, and scratch directories towards the agent session that uses them. In the TUI, `b` goes round
- **Limits** -- `[[limits]]` in the config warns when a project, agent or session holds too much, counting what it is using right now
- **Quick rescans (macOS)** -- what a scan learns about a directory is used again until the system's own change log shows something in it changed; no background process is needed
- **Confirms what it deletes** -- items with no other copy are named one by one and need the word `delete`; anything offered for being idle or unique that changed since it was listed is kept
- **Streaming results** -- TUI updates as each rule completes, no waiting for full scan
- **Docker and Homebrew** -- detects and prunes containers, images, volumes, caches, and unneeded formulae
- **Gitignore-aware** -- finds large directories ignored by git in your projects
- **No double counting** -- overlapping findings from different rules are collapsed so the reported total is the space a clean actually returns
- **Measured, not estimated** -- sizes come from allocated blocks, hard links and APFS clones count once and only when their last copy goes, the disk's free space is shown before and after, and `docker prune`, `brew cleanup` and `git gc` report back what they actually reclaimed
- **LLM model detection** -- finds Ollama, HuggingFace, LM Studio, GPT4All, Jan AI, and llama.cpp caches
- **Duplicate detection** -- XXH3-based file deduplication (opt-in)
- **Background monitor** -- daemon that alerts when disk usage exceeds thresholds
- **JSON output** -- machine-readable scan results with save/load support
- **Shell completions** -- auto-generated completions for bash, zsh, fish, and more
- **Self-update** -- `sweeprs upgrade` checks for and installs the latest version
- **Dry-run by default** -- never deletes anything unless you pass `--force`
- **Configurable** -- TOML config with camelCase support for thresholds, excludes, defaults, and category toggles

## Installation

### Quick install (latest release)

```bash
curl -fsSL https://raw.githubusercontent.com/salamaashoush/sweeprs/main/scripts/install.sh | bash
```

Or install a specific version:

```bash
VERSION=0.2.0 curl -fsSL https://raw.githubusercontent.com/salamaashoush/sweeprs/main/scripts/install.sh | bash
```

Custom install directory:

```bash
INSTALL_DIR=~/.local/bin curl -fsSL https://raw.githubusercontent.com/salamaashoush/sweeprs/main/scripts/install.sh | bash
```

### Build from source

Requires Rust 1.98+ (stable).

```bash
cargo install --path .
```

Or:

```bash
git clone https://github.com/salamaashoush/sweeprs.git
cd sweeprs
cargo build --release
# Binary at target/release/sweeprs
```

## Usage

### Interactive TUI

```bash
sweeprs
```

Launches the full-screen terminal interface. Scans automatically on startup.

### Scan

```bash
# Scan everything: each category with its largest items, the rest summed
sweeprs scan

# List every item instead (also works with clean)
sweeprs scan -v

# Scan a specific category
sweeprs scan --category build

# Output as JSON
sweeprs scan --json

# Save scan results to file
sweeprs scan --save results.json

# Load previous scan results
sweeprs scan --load results.json

# Only show entries matching a pattern
sweeprs scan -f 'node_modules'
sweeprs scan -f '~/Projects/**'

# Exclude patterns
sweeprs scan -E node_modules -E '.venv'

# Only entries larger than 1 GiB
sweeprs scan --min-size 1G

# Combine filters
sweeprs scan -c cache -E '**/homebrew/**' --min-size 500M
```

### Clean

```bash
# Dry-run clean using config defaults (shows what would be deleted)
sweeprs clean

# Actually delete using config defaults
sweeprs clean --force

# Clean specific categories
sweeprs clean cache build --force

# Clean multiple categories at once
sweeprs clean cache build deps browser --force

# Clean everything (all categories)
sweeprs clean all --force

# Include Danger items (default: Safe and Caution, see default_clean_safety)
sweeprs clean all --force --all

# Clean only matching entries
sweeprs clean all --force -f '~/Projects/old-app/**'

# Skip confirmation prompt
sweeprs clean all --force --yes

# Clean with size filter
sweeprs clean --force --min-size 1G
```

### Common Recipes

```bash
# Delete all Rust target/ directories across every project
sweeprs clean build --force -f 'target' -y

# Delete all node_modules/ directories
sweeprs clean deps --force -y

# Clean everything over 1 GiB
sweeprs clean --force --min-size 1G

# Clean all caches except Homebrew
sweeprs clean cache --force -E '**/homebrew/**' -y

# Clean everything under a specific workspace
sweeprs clean --force -f '~/Projects/old-workspace/**' -y

# Nuke all node_modules except in one project
sweeprs clean deps --force -E '~/Projects/main-app/**' -y

# Preview what big items exist (dry-run, no deletion)
sweeprs clean --min-size 500M

# Clean Docker images and build cache
sweeprs clean docker --force --all -y

# Clean LLM models (Ollama, HuggingFace, LM Studio, etc.)
sweeprs clean llm --force --all -y

# Clean Homebrew outdated cache and unneeded formulae
sweeprs clean cache --force -f 'brew:*' -y

# Clean caches and build artifacts together
sweeprs clean cache build --force -y

# Export full scan to JSON for scripting
sweeprs scan --json > scan-results.json

# Find the biggest items across all categories
sweeprs scan --min-size 2G
```

### List Categories

```bash
# Show all available categories with safety levels and CLI args
sweeprs categories
```

### Monitor

```bash
# Start background disk usage monitor
sweeprs monitor

# Check status
sweeprs monitor --status

# Stop the monitor
sweeprs monitor --stop

# Run in foreground (for debugging)
sweeprs monitor --foreground

# Install as a system service (starts on login)
sweeprs monitor --install    # launchd on macOS, systemd user service on Linux

# Remove the system service
sweeprs monitor --uninstall
```

### Shell Completions

```bash
# Auto-detect shell and print completions
sweeprs completions

# Generate for a specific shell
sweeprs completions bash
sweeprs completions zsh
sweeprs completions fish

# Install completions to your shell config
sweeprs completions --install
```

### Self-Update

```bash
# Update to the latest version
sweeprs upgrade
```

### Config

```bash
# Generate default config file
sweeprs config --init

# Show config file location
sweeprs config --path
```

## TUI Keybindings

| Key | Action |
|---|---|
| `j` / `Down` | Move cursor down |
| `k` / `Up` | Move cursor up |
| `l` / `Right` / `Enter` | Expand node or move to first child |
| `h` / `Left` | Collapse node or jump to parent |
| `Space` | Toggle selection |
| `d` | Delete selected items |
| `r` | Rescan |
| `g` | Jump to top |
| `G` | Jump to bottom |
| `o` | Open in file manager (Finder on macOS, xdg-open on Linux) |
| `y` | Copy path to clipboard (pbcopy on macOS, wl-copy/xclip on Linux) |
| `/` | Search / filter entries |
| `Esc` | Clear search or go back |
| `q` | Quit |
| `Ctrl+C` | Force quit |

**Search mode** (`/`): Type to filter entries by name. Press `Enter` to apply the filter, `Esc` to cancel. While a search filter is active, only matching entries are shown in the tree.

### Agent leftovers

Agents build into `~/.cache/<name>-target`, clone reference repositories into
`/tmp` and write scratch trees into `$TMPDIR`, and nothing but the session's
own record says whose they were. sweeprs reads the session records of Claude
Code, Codex, Gemini CLI, Qwen Code, opencode (its SQLite database through the
`sqlite3` shell, and the older JSON storage), Cline and Roo Code for the
commands that create paths (`mkdir`, `git clone`, `git worktree add`,
`--target-dir`, `CARGO_TARGET_DIR=`, copy and redirect targets) and the files
the agent wrote, and lists a directory as
`Left by <agent> "<session title>" (<date>)`
only when:

- it sits directly in `~/.cache`, `$TMPDIR`, `/tmp` or `/var/tmp`;
- it was born after the command that names it, so a cache the agent merely
  wrote into is not claimed;
- the session has been quiet for an hour and nothing inside changed in that
  hour;
- it holds no socket or FIFO and you own all of it.

Parsed records are cached by size and modification time, so only a running
session's record is read again. GitHub Copilot CLI is not covered: its source
is not public and its session format is undocumented.

To clean up as each session ends, add a `SessionEnd` hook to
`~/.claude/settings.json`:

```json
{
  "hooks": {
    "SessionEnd": [
      { "hooks": [{ "type": "command", "command": "sweeprs clean --session - --force --yes" }] }
    ]
  }
}
```

`sweeprs clean --session <id>` lists one session's leftovers without deleting
anything.

## Categories

| Category | CLI Arg | Safety | What it finds |
|---|---|---|---|
| Package Caches | `cache` | Safe | npm, Yarn, pnpm, Bun, Deno, Cargo, Go, pip, uv, Poetry, Maven, Gradle, NuGet, Composer, Dart, Zig, ccache, sccache, Bazel, Homebrew, Scoop and others; browsers that Playwright, Puppeteer and Cypress download. The Maven repository is Caution: `mvn install` puts your own builds there |
| Build Artifacts | `build` | Safe | Rust `target/`, Maven, Gradle, Swift, CMake, Xcode, framework caches (.next, .nuxt, .turbo and others), git repack leftovers, `git gc` candidates. Directories a tool marked with `CACHEDIR.TAG` outside projects are Caution. Ignored directories that do not look like build output are Danger, and nothing git tracks is offered |
| Installed Dependencies | `deps` | Safe | node_modules/, .venv/, vendor/, CocoaPods `Pods/`, Terraform providers |
| Browser Caches | `browser` | Safe | Chrome, Firefox, Brave, Edge, Safari (macOS) caches |
| IDE Caches | `ide` | Safe | VS Code, Cursor, JetBrains, Zed, Sublime, Xcode (macOS) caches, workspace state for deleted folders, `state.vscdb` rollback copies, aged local file history |
| App Caches | `app-cache` | Safe | Caches of every Chromium browser profile and Electron app, sandboxed app caches (macOS), Spotify, Teams, Zoom, Steam and others. Sign-ins and offline data are never offered |
| Rust Toolchains | `toolchain` | Caution | Old rustup toolchains, Python/Node/Ruby versions, Conda environments |
| Docker | `docker` | Caution | Images, stopped containers, build cache. Volumes, VM disks (Colima, Lima, Podman, WSL) are Danger: databases live there |
| Log Files | `logs` | Caution | System logs in /var/log, diagnostic reports, ~/Library/Logs (macOS) |
| Old Downloads | `downloads` | Caution | What has been in Downloads longer than the configured age (default 30 days), counted from its arrival |
| macOS Specific | `macos` | Caution | Time Machine local snapshots, Apple app caches. Xcode archives, message attachments and containers of removed apps are Danger |
| Linux Specific | `linux` | Caution | systemd journal, pacman/apt/dnf caches, snap, flatpak. Old kernels and Wine/Proton prefixes are Danger |
| System Junk | `system-junk` | Caution | Temp files idle for a day, app copies killed browsers leave behind, old installers in Downloads, core dumps, crash reports |
| Mobile Backups | `mobile-backup` | Safe | Xcode device support files. iPhone and iPad backups are Danger |
| LLM Models | `llm` | Caution | Ollama (per model, through `ollama rm`), Hugging Face, LM Studio, llama.cpp, Whisper, PyTorch hub, ModelScope, Kaggle, Jan, GPT4All. Chat histories of the apps are Danger |
| Simulators | `simulator` | Caution | iOS simulator runtimes and devices, Android AVDs and system images |
| AI Tools | `ai` | Caution | Superseded Claude Code versions, Claude Desktop VM, Claude/Cursor/Codex/Copilot caches and downloaded extensions |
| AI Agent Sessions | `agent-sessions` | Danger | Transcripts, chat threads, rewind checkpoints and clean pushed worktrees from Claude Code, Codex, Cursor, Gemini CLI, Copilot CLI, Zed, opencode and other agents -- only once idle past the configured age |
| Agent Leftovers | `agent-leftovers` | Caution | Old scratch of coding agents in `/tmp` and `$TMPDIR`, and directories Claude Code, Codex, Gemini CLI, Qwen Code, opencode, Cline and Roo Code sessions created, attributed to the session from its record |
| Trash | `trash` | Danger | Trash contents, on external disks too; the Recycle Bin on Windows |
| Large Files | `large-files` | Danger | Files over 250 MB (configurable) |
| Duplicates | `duplicates` | Danger | Identical files by content hash (disabled by default) |

### Additional Rule Modules

Beyond the main categories above, sweeprs includes specialized rules for:

- **Conda/Mamba** -- miniconda3, anaconda3, miniforge3, mambaforge environments and package caches
- **Android** -- SDK system images, Gradle wrapper distributions, daemon logs, AVD emulators
- **Python** -- `__pycache__` directories across all projects
- **Containers** -- Podman, Lima VMs, Colima (alternative Docker runtimes)
- **Cloud CLIs** -- gcloud, AWS CLI, Terraform plugins, Azure CLI caches
- **Homebrew** -- outdated downloads, autoremove candidates

### Git repositories

Linked worktrees are found as well as plain clones: in a worktree `.git` is a
file, not a directory, and testing for a directory made every worktree on the
machine invisible to the rules that work from a project root.

Rules about a project's *contents* -- gitignored output, staleness, empty
directories -- run per worktree, because each has its own files. Rules about a
repository's *history* -- gc, LFS, rerere -- run once per object store, since a
stack of worktrees shares one. Keying those off working trees would repack the
same repository once per worktree and count the same reclaimable bytes that many
times.

sweeprs offers a `git gc` for a repository only when `git count-objects -v` says a
repack can actually hand space back -- loose objects, leftover garbage, or an
untidy pack count. A repository that is already packed is skipped, however large
its `.git` is, and the figure shown is derived from those numbers rather than
from a percentage of the directory size. After the run, the space reported is
the measured difference, not the estimate.

The command run is a plain `git gc`. sweeprs does not use `--aggressive` (a full
delta-chain rebuild that costs minutes on a large repository for a marginal
gain), does not pass `--prune=now` (which drops the grace period protecting
objects a concurrent git process just wrote), and never expires reflogs -- those
are what makes a lost commit recoverable. Repositories with a rebase, merge,
cherry-pick, bisect, or another git process in flight are left alone entirely --
including when the operation is running in one of the linked worktrees, which
holds references into the same shared object store.

Interrupted repacks leave `tmp_pack_*` / `tmp_obj_*` files behind, sometimes
gigabytes of them. Those are reported separately once they are more than a day
old, and deleting them is an ordinary file removal.

### AI agent sessions

An agent's transcript is the only record of a conversation, and its checkpoints
are the only way to undo an edit it made. Neither is re-downloadable, so nothing
in this category is ever marked Safe and the category itself is Danger: the
default clean skips it, and so does the `[c]aution+safe` answer at the
confirmation prompt. Reaching it takes `sweeprs clean agent-sessions --all` or
picking it by number.

What makes any of it offerable is age. Only sessions untouched for longer than
`categories.agent_session_days` (default 30) are listed, because below that
`--resume`, `--continue` and rewind can still reach them. The age is the newest
file anywhere under the session, not the directory's own timestamp.

Transcripts and checkpoints, all Danger: Claude Code transcripts and file
checkpoints, Codex rollouts (live and archived), Cursor agent sessions, chat
threads, per-project agent transcripts and edit snapshots, Gemini CLI project
sessions and chat history, Qwen Code chats and checkpoints, Copilot CLI
sessions, Cline sessions and tasks (in `~/.cline` and in every VS Code fork),
Roo Code tasks, opencode edit snapshots, and Aider chat histories inside
repositories. Zed's agent threads, Goose's and Continue's sessions and
opencode's legacy session store share one database or index each, so they are
only offered whole.

Scratch and logs, Caution: Claude Code shell snapshots, session environments,
paste cache, debug logs and unsent telemetry; Codex temp files, logs and shell
snapshots; Copilot CLI logs, Cursor AI edit tracking, opencode logs and tool
output, and Zed hang traces.

Claude Code state whose session was already deleted (checkpoints, environments,
todo lists and tool results with no transcript left) is listed once it is a day
old rather than after the full cutoff, since nothing can reach it. Only state
named after a session id qualifies. `CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
`GEMINI_CLI_HOME`, `QWEN_HOME`, `COPILOT_HOME`, `CLINE_DIR`, `CLINE_DATA_DIR`
and `XDG_DATA_HOME` are honoured.

Agent worktrees are real source trees, so age is not what makes them safe to
offer. Cursor's (`~/.cursor/worktrees`), Codex's (`~/.codex/worktrees`),
opencode's (`~/.local/share/opencode/worktree`) and Claude Code's
(`<repo>/.claude/worktrees`) are each listed only once git
confirms there is nothing in them to lose: no modified or untracked file
(whatever `status.showUntrackedFiles` says), no ignored file other than
regenerable output such as `node_modules/` (an ignored `.env` keeps it), and a
HEAD that some remote branch already contains. A standalone clone, or a
worktree git cannot open because its `gitdir` was pruned, is kept too. A kept
worktree is reported with the reason and a size of zero and cannot be selected,
so you are told it is there without being able to delete it. Cleaning runs
`git worktree remove`, which re-checks the tree and unregisters it from the
repository.

Scratch directories are under Agent Leftovers. Their layout changes between
agent versions, so sweeprs does not rely on it. It judges each directory by what
is in it:

- nothing changed for `temp_age_hours` (24), no program has it open and none
  listens on a socket in it: offered whole;
- otherwise its parts are judged one by one;
- build output (`CACHEDIR.TAG`, `target/`, `node_modules/`) needs one quiet hour;
- a checkout in use gives up only its build output and dependencies;
- scratch quiet for an hour but not a day is listed as Danger, to pick by hand;
- anything of 1 GiB or more that is in use is listed as such and never cleaned.

Dotfile roots are never named. `~/.claude`, `~/.codex` and `~/.cursor` also hold
credentials, config, memories, rules and skills; only individual subdirectories
that the tool regenerates are listed.

## Filter Patterns

Patterns use glob syntax powered by the `globset` crate.

**Basename matching** -- patterns without `/` match the final path component:
```bash
sweeprs scan -f 'node_modules'    # matches any node_modules/ anywhere
sweeprs scan -f 'target'         # matches any target/ anywhere
sweeprs scan -E '*.log'           # exclude anything ending in .log
```

**Full path matching** -- patterns with `/` match against the absolute path:
```bash
sweeprs scan -f '~/Projects/**'                # everything under Projects/
sweeprs scan -f '/Users/me/Projects/foo/**'   # specific project subtree
sweeprs scan -E '~/Projects/important-app/**' # exclude a specific project
```

**Tilde expansion** -- `~` is expanded to your home directory automatically.

**Multiple patterns** -- repeat `-f` or `-E` for multiple patterns (ORed together):
```bash
sweeprs scan -f 'node_modules' -f '.cache' -f 'target'
sweeprs scan -E 'node_modules' -E '.venv' -E 'target'
```

**Size filter** -- `--min-size` accepts `K`, `M`, `G` suffixes (binary units):
```bash
sweeprs scan --min-size 100M
sweeprs scan --min-size 1G
sweeprs clean all --force --min-size 500M
```

**Global excludes** -- set patterns in your config to always exclude certain paths:
```toml
[general]
global_excludes = ["~/Projects/important-app/**", "*.iso"]
```

These are merged with any CLI `--exclude` patterns automatically.

## Configuration

Config file location:
- macOS: `~/Library/Application Support/sweeprs/config.toml`
- Linux: `~/.config/sweeprs/config.toml`

Generate a default config with `sweeprs config --init`.

All multi-word keys accept both `snake_case` and `camelCase`:
```toml
# Both of these work:
confirm_before_delete = true
confirmBeforeDelete = true
```

### Full Config Reference

```toml
[general]
confirm_before_delete = true    # Prompt before deletion in TUI (Danger items always prompt)
cli_dry_run_default = true      # CLI clean is dry-run unless --force
output_format = "table"         # "table" or "json"
global_excludes = []            # Glob patterns to always exclude

# Default categories for `sweeprs clean` when no category is specified.
# If empty, all enabled categories are used.
# Example: ["cache", "build", "browser", "ide", "app-cache"]
default_clean_categories = ["cache", "build", "..."]  # see config.example.toml

# Default safety level for `sweeprs clean` when --all is not passed.
# "safe" = only Safe items, "caution" = Safe + Caution, "all" = everything
default_clean_safety = "caution"

[scan]
threads = 0                     # 0 = auto-detect CPU count
project_roots = []              # Where projects are; default: Workspace, Projects, Developer, Code, src, dev

[categories]
download_age_days = 30          # Age threshold for old downloads
temp_age_hours = 24             # Idle time after which temp files and agent scratch are offered
large_file_threshold = 262144000  # 250 MB - threshold for large file detection
large_file_dirs = ["~/Downloads", "~/Desktop"]
enable_duplicates = false       # Duplicate detection is opt-in (CPU-intensive)
duplicate_min_size = 1048576    # 1 MB - minimum size for duplicate scan
duplicate_dirs = []             # Directories to scan for duplicates

# Toggle individual categories on/off
[categories.enabled]
package_cache = true
build_artifact = true
installed_deps = true
browser_cache = true
ide_cache = true
rust_toolchain = true
docker = true
log_file = true
trash = true
old_download = true
large_file = true
duplicate = false               # Disabled by default
macos_specific = true
linux_specific = true
app_cache = true
system_junk = true
mobile_backup = true
llm_models = true
simulator = true
ai_tools = true

[monitor]
poll_interval_secs = 3600       # Check interval (1 hour)
warning_threshold_percent = 80  # Warn at this disk usage %
critical_threshold_percent = 90 # Critical alert at this %
auto_clean = true               # Delete Safe items when the warning threshold is passed
```

### Limits

```toml
[[limits]]
per = "session"   # project, agent, session or category
size = "20G"
```

A scan names every owner over a limit, and the monitor sends a notification.
What is in use counts too: a session that is still running is usually the one
filling the disk. With a limit set, the monitor scans every time it polls.

### Your Own Cache Rules

The caches sweeprs knows by name are data, not code. To add one, put a `.toml`
file in the `rules` directory beside your config (`sweeprs config` prints it):

```toml
[[cache]]
name = "Acme build cache"
category = "cache"        # any name from `sweeprs categories`
safety = "caution"        # safe, caution or danger
paths = ["cache:acme", "$ACME_CACHE_DIR", "~/.acme/artifacts"]
```

Your files are read exactly like the built-in
[`caches.toml`](src/rules/caches.toml), which describes the path templates. A
rule with a built-in name replaces that rule, and `paths = []` turns it off. A
mistake in a rule file stops sweeprs with the file's name rather than being
skipped.

### Recommended Config for Automated Cleanup

For CI or cron jobs that should clean common safe caches automatically:

```toml
[general]
confirm_before_delete = false
cli_dry_run_default = false
default_clean_categories = ["cache", "build", "browser", "ide", "app-cache"]
default_clean_safety = "safe"
```

Then run `sweeprs clean -y` to clean those categories without any prompts.

### Category CLI Arg Reference

Use these names with `sweeprs scan --category` or `sweeprs clean`:

| CLI Arg | Category |
|---|---|
| `cache` | Package Caches | `cache` | Safe | npm, Yarn, pnpm, Bun, Deno, Cargo, Go, pip, uv, Poetry, Maven, Gradle, NuGet, Composer, Dart, Zig, ccache, sccache, Bazel, Homebrew, Scoop and others; browsers that Playwright, Puppeteer and Cypress download. The Maven repository is Caution: `mvn install` puts your own builds there |
| `build` | Build Artifacts | `build` | Safe | Rust `target/`, Maven, Gradle, Swift, CMake, Xcode, framework caches (.next, .nuxt, .turbo and others), git repack leftovers, `git gc` candidates. Directories a tool marked with `CACHEDIR.TAG` outside projects are Caution. Ignored directories that do not look like build output are Danger, and nothing git tracks is offered |
| `deps` | Installed Dependencies |
| `browser` | Browser Caches |
| `ide` | IDE Caches |
| `toolchain` | Rust/Python/Node Toolchains |
| `docker` | Docker | `docker` | Caution | Images, stopped containers, build cache. Volumes, VM disks (Colima, Lima, Podman, WSL) are Danger: databases live there |
| `logs` | Log Files |
| `trash` | Trash |
| `downloads` | Old Downloads | `downloads` | Caution | What has been in Downloads longer than the configured age (default 30 days), counted from its arrival |
| `large-files` | Large Files |
| `duplicates` | Duplicates |
| `macos` | macOS Specific | `macos` | Caution | Time Machine local snapshots, Apple app caches. Xcode archives, message attachments and containers of removed apps are Danger |
| `linux` | Linux Specific | `linux` | Caution | systemd journal, pacman/apt/dnf caches, snap, flatpak. Old kernels and Wine/Proton prefixes are Danger |
| `app-cache` | App Caches | `app-cache` | Safe | Caches of every Chromium browser profile and Electron app, sandboxed app caches (macOS), Spotify, Teams, Zoom, Steam and others. Sign-ins and offline data are never offered |
| `system-junk` | System Junk | `system-junk` | Caution | Temp files idle for a day, app copies killed browsers leave behind, old installers in Downloads, core dumps, crash reports |
| `mobile-backup` | Mobile Backups | `mobile-backup` | Safe | Xcode device support files. iPhone and iPad backups are Danger |
| `llm` | LLM Models | `llm` | Caution | Ollama (per model, through `ollama rm`), Hugging Face, LM Studio, llama.cpp, Whisper, PyTorch hub, ModelScope, Kaggle, Jan, GPT4All. Chat histories of the apps are Danger |
| `simulator` | Simulators |
| `ai` | AI Tools |
| `agent-leftovers` | Agent Leftovers | `agent-leftovers` | Caution | Old scratch of coding agents in `/tmp` and `$TMPDIR`, and directories Claude Code, Codex, Gemini CLI, Qwen Code, opencode, Cline and Roo Code sessions created, attributed to the session from its record |

## Architecture

```
src/
  main.rs            CLI entry point (clap)
  commands/
    upgrade.rs       Self-update via GitHub releases
    completions.rs   Shell completion generation and installation
  tui/               Interactive terminal UI (ratatui)
    app.rs           Application state, key handling, search/filter
    views/           Rendering: main tree view, confirm dialog, help bar
    tree.rs          Hierarchical data model for scan results
  sys/               What differs between systems: sizes, sharing, ownership, processes
    macos.rs         Directory listing with getattrlistbulk
    macos_changes.rs What changed since a position in the FSEvents log
    unix.rs, windows.rs
  scanner/
    mod.rs           Scan orchestration
    tree.rs          What deleting a tree frees
    disk_map.rs      Facts about directories, kept in SQLite while they stay true
    project_index.rs Projects and repositories, walked once per scan
    cli_cache.rs     Output of docker, brew, simctl and others, fetched once per scan
  rules/
    mod.rs           CleanupRule trait, rule registry, overlap resolution
    caches.toml      Every cache known by name, for every system, as data
    known_dirs.rs    Reads caches.toml and your own rule files
    temp.rs          Temp directories and agent scratch
    tagged_caches.rs Directories marked with CACHEDIR.TAG
    chromium.rs      Chromium browser and Electron app caches
    ...              One file per remaining topic
  cleaner.rs         Selection, confirmation and reporting
  removal.rs         Deletes a tree past errors, and around files in use
  guard.rs           What no rule may ever delete
  in_use.rs          Which files, sockets and directories programs are using
  virtual_entry.rs   Entries that stand for a command, such as `docker:Images`
  history.rs         How large everything was at earlier scans
  owners.rs          The project and agent session something belongs to
  limits.rs          Owners that hold more than the config allows
  store.rs           Opening the SQLite databases
  filter.rs          Globs, sizes and excludes
  config.rs          TOML configuration with camelCase alias support
  monitor/           Background daemon (launchd, systemd, Task Scheduler)
```

**Key design decisions:**
- **One directory reader** -- size measuring and temp discovery read directories through `sys::read_dir`, a bulk system call on macOS
- **Shared answers per scan** -- the project index and command output are fetched once per scan, beside the rules, and dropped before the next
- **Streaming scan updates** -- mpsc channel pushes results to TUI as each rule completes
- **Synthetic paths** -- Docker and Homebrew entries use `docker:` / `brew:` path prefixes mapped to prune commands
- **Safety-first** -- Danger entries need `--all`; every delete passes `guard.rs`, whatever rule asked for it; an unattended clean that cannot tell which files are open deletes nothing
- **Partial deletion tracking** -- cleaner measures actual freed bytes rather than assuming full entry size

## License

MIT
