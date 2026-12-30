# The same projects and conversations on two computers

```sh
osmosis sync --watch -- koppi run main --      # runs on: each change is on the other computer within seconds
osmosis monitor                                # all that goes on, live. q ends it
osmosis status                                 # what needs a person
osmosis sync --use here PROJECT -- koppi run main --   # after a stop: this side counts, or --use there
osmosis undo PROJECT                           # bring back what the last sync replaced here
osmosis sync --dry-run -- koppi run main --    # only say what it would do
```

`scripts/install-sync.sh` installs the first one as the service `osmosis-sync`, on one computer of the two. The
other one only needs the program, in the same version. Everything goes through the command after `--`: osmosis
opens no port. `scripts/update.sh main` puts a new version on both at once: two versions do not talk to each other.

## More than two computers

The service has one partner, but a computer can answer several services. So three computers make a chain: `x` and `main2`
both sync with `main`, and a change goes through it. While the one in the middle is away, the others do not see each other.
Tried with three computers that all wrote at once. "another osmosis works on it" in the journal is normal then: it tries again.

## What is synced

- **Each project in `~/dev`**, also linked worktrees, submodules and projects in projects: the checked out
  branch, all branches and tags, what the last fetch saw, remotes, hooks, `info/exclude`, all files that git does
  not ignore, and `.env*`. The index and the stash stay on their computer. When a new commit arrives, what was
  staged there is only changed, not staged.
- **Files in `~/dev` without git**, together by their first directory.
- **Conversations** of Claude, Codex and agy (`src/folder.rs` has the directories). agy has live databases: `koppi-sync agy`
  of koppi makes whole copies, and osmosis carries those.
- **Logins**, so that the other computer can do the same work:
  - The vaults of Finer Pass (`pass`), encrypted. The key of each device stays on its computer: a new one is let in once
    with `pass vault authorize`.
  - The accounts and tokens of `mailbox` (`~/.mailbox`, `~/.gmail-mcp`, `~/.config/mailbox`) and the client in
    `~/.config/google-oauth`.
  - The browser profiles of `web3` (`WEB3_PROFILE`). They are live databases too: `koppi-sync web3` makes whole copies while
    no browser has them open, and what was used last wins.

  Not the logins of the agents, GitHub and Cloudflare: their tokens work only once, and `tokenhub` has them for all
  computers. SSH and GPG keys stay on their computer.

A new project comes by itself. Not synced: builds and caches (`JUNK` in `src/lib.rs`), files above 1 GB, and the
paths in `~/.config/osmosis/left-out`, one below `~/dev` on each line. That file is only needed on the computer
with the service. Restart the service after a change.

## Who wins

osmosis remembers the last state that both had. What only one side changed since then goes to the other one, for
each file, branch and tag by itself. So two agents can work on two branches, or on different files of one
branch, on two computers. It stops the project, writes nothing and shows a notification when:

- both sides changed the same file, or made commits on the branch that is checked out
- a project disappeared on one side (a linked worktree just goes: its commits are in the project)
- half of the files would go without a commit

In a conversation usually one side only went on: the longer one stays. If both wrote, the newer one stays, the
other one goes to `~/.local/state/osmosis/folders/replaced` for 30 days, and the journal of the service says so. A conversation that one side
deletes stays on the other one, because the agents remove old ones by themselves.

Logins follow the same rule, but not the keyring of a vault. Without it the vault cannot be opened, so when it is
different on both sides osmosis writes nothing and asks: move the wrong `keyring.json` away.

## Safety

- It does nothing while git works there, or while a merge or a rebase is open. After an hour it says so.
- All new files are written next to the project and checked by their hash first. A file that changed meanwhile
  stops the write.
- After the write it reads the project again and checks each thing that it wrote.
- What was replaced stays for 30 days in `~/.local/state/osmosis/undo`, and the old commits in `refs/osmosis/undo`.
  An undo can be undone, and goes to the other computer like each other change.
- Each write has a mark. After a cut at any moment the next run knows which files each side got, so half of a write
  is not a question for a person.
- A file is exchanged in one step and the old one is looked at once more after that. What an editor saved in the last
  moment goes back to its place.
- A file that git ignores on one side and not on the other is never written over. It says which one to move or remove.
- A file that is written many times a second holds up its project until it rests. Let git ignore such logs.
- `nothing_is_lost_when_it_is_killed_all_the_time` in `tests/sync.rs` writes on both sides while the sync is killed.
  `OSMOSIS_TORTURE=45 OSMOSIS_SEEDS=8 OSMOSIS_FIRST_SEED=100` runs it longer and with other numbers. `tests/power/run.sh`
  does it with the power: it kills a virtual machine.
- A power cut: what both have is noted only when it is on both disks, and content is on the disk before it gets its
  name. A conversation whose end is lost gets it from the other computer. Empty objects and old locks of git, which
  it leaves behind by itself, are repaired with the objects of the other computer.
- A new project that was cut off in the middle starts again. It never looks like a whole one.
- It stops before the disk is full, with 1 GB left.
- Nothing that a project names (hooks, filters) runs.
- When the other computer does not answer for an hour, it says so. `osmosis status` has the time of the last answer.

## How it finds changes

The kernel tells it (inotify), here and there. Only that project, or that file of a conversation, is looked at.
A run that looks at everything comes at the start, after each lost connection and every 30 minutes, so a
change that was not told is only late. That run asks git only in projects where a size, a time or an inode changed.

Of a large conversation only the blocks of 128 KB that changed are sent. Sending takes at most 2 MB/s on each
connection (`SPEED` in `src/link.rs`), so that a laptop with a slow uplink stays usable. A file that changes all
the time is sent every few seconds, not each time.

Two connections do the work. The first one has what changes now, so that it is there within seconds. New projects,
and changes of more than 20 MB, wait in a queue for the second one, the small ones first. A project goes in parts
of 1 MB to `~/.local/state/osmosis/stock` on the other computer, and is only written when all of it is there:
it needs little memory, and goes on where it stopped after a lost connection.

`osmosis monitor` shows both, the queue, the speed of the last minute, what was done and what needs a person. It runs
on the computer with the service, and only reads the file that the service writes to memory (`src/board.rs`).
Not in a terminal it prints one picture.

## Compared with Syncthing

Measured on 2026-12-26 between a laptop and a server, 206 projects and 117,000 files of conversations, with
agents at work:

| | Syncthing | osmosis |
|---|---|---|
| A file in a project is on the other side after | 10 to 31 s | 1 to 2 s |
| A line in a conversation | 18 to 34 s | 4 to 5 s |
| A repository in the middle of a commit | arrives in pieces | arrives whole |
| The same file on both sides | a copy with another name | stops and asks |
| It cannot reach the other side, or the disk is full | silent | a notification |

## Not synced

A repository that lost its parts, such as a worktree of another computer: only its files are synced.

Sparse checkouts, clones without all files (`--filter`), projects that borrow objects from another one. The monitor
lists them, and nobody is asked to do anything.
Before macOS can run the service, it needs another way than inotify; `osmosis sync` works there with a timer.
