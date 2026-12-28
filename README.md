# osmosis

osmosis keeps `~/dev` projects, coding agent conversations, and tool logins the same on two
computers. It also saves local versions of uncommitted work in every git project. It runs as
one Rust binary over `ssh` or `koppi run`, needs no server or open network port, and moves
each project from one whole state to another instead of file by file.

## What it does

- **Project-level two-way sync.** Commits travel with git. Uncommitted files and `.env*` files
  travel with the commit they belong to. Branches, tags, remotes, hooks, and `info/exclude`
  stay in sync, while the git index, stash, locks, and build directories stay on each computer.
  If both computers change the same file or checked-out branch, osmosis stops that project,
  writes nothing, and shows a notification.
- **Agent conversations and tool logins.** Syncs Claude, Codex, and agy conversations, encrypted
  Finer Pass (`pass`) vaults, `mailbox` and `gmail-mcp` accounts, `google-oauth` config, and
  `web3` browser profiles. For large conversations, osmosis sends only changed 128 KB blocks.
- **Five-minute snapshots.** `osmosis keep` commits the current files of every git project in
  `~/dev` to `refs/keep/<computer>/main` without changing the checked-out branch, the index,
  or the working files.
- **Read-only comparison.** `osmosis compare` lists differences in `~/dev` between two
  computers without writing files or changing git state.
- **Crash and conflict recovery.** osmosis writes new files to temporary paths, checks each
  file by SHA-256 hash, and renames them into place. Replaced files stay for 30 days, and
  `osmosis undo <project>` restores them.

## Installation

Prerequisites: [just](https://github.com/casey/just), `git`, and `podman` on Linux, or a Rust
toolchain on macOS. Run `just` with no arguments to see all targets in `justfile`.

Both computers must run the same version of `osmosis`. Two different versions do not talk to
each other.

- `just build`: build the binary
- `just install`: install on each computer, including the remote peer
- `just install sync`: install the live sync service on one of the two computers
- `just update <koppi>`: update a `koppi` peer and the local sync service together
- `just uninstall`: remove installed binaries and services

To sync over SSH or to a host other than `koppi run main --`, edit the command after `--` in
`~/.config/systemd/user/osmosis-sync.service`, then reload and restart the service.

## Basic usage

```sh
osmosis sync --watch -- ssh <host>                  # keep ~/dev and conversations in sync
osmosis sync --dry-run -- ssh <host>                # show what sync would do without writing
osmosis monitor                                     # live status of transfers, queue, and alerts
osmosis status                                      # show stopped projects and last peer contact
osmosis sync --use here <project> -- ssh <host>     # resolve a conflict using this side (or there)
osmosis undo <project>                              # restore files replaced by the last sync
osmosis compare -- ssh <host>                       # read-only diff of ~/dev between both hosts
osmosis keep                                        # save uncommitted state to refs/keep/
osmosis unkept                                      # list directories in ~/dev outside git
```

Replace `ssh <host>` with `koppi run main --` or any command that starts a program on the peer.

## Testing and development

Run `just` to list all development targets:

- `just test`: run unit and integration tests
- `just test-power`: run KVM power-cut tests
- `just lint`: run formatting check and clippy
- `just fmt` and `just fmt-check`: format Rust sources or check formatting
- `just clean`: remove build artifacts

## Documentation

| Document | Contents |
|---|---|
| [Sync](docs/sync.md) | Two-way sync of projects, conversations, and logins, conflict rules, and safety checks |
| [Keep](docs/keep.md) | Five-minute snapshots of uncommitted work under `refs/keep/` and how to restore files |
| [Compare](docs/compare.md) | Read-only comparison of `~/dev` between two computers |
| [Design](docs/design.md) | Architecture, Syncthing comparison, and multi-computer design notes |
