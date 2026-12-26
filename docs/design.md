# tandem: the same projects and conversations on each computer

Status: a proposal, except [versions of everything](keep.md), [compare](compare.md) and the
[sync of named projects](sync.md), which are built. `tandem` is a working name.

It replaces Syncthing and `peti-sync` for `~/dev` and the conversations of Claude, Codex and agy.

## What Syncthing does here

Measured on `main` on 2026-12-26.

| | Files | Size | Changed in a day |
|---|---|---|---|
| `~/dev`, work files (no builds) | 112,040 | 21.0 GB | 565 files, 143 MB |
| `~/dev`, inside `.git` | 100,599 | 11.2 GB | 3,869 files, 1,156 MB |
| Claude conversations | 15,177 | 9.7 GB | 445 files, 799 MB |
| Codex conversations | 2,367 | 2.8 GB | 2 files, 1 MB |
| agy conversations (SQLite) | 2,252 | 3.8 GB | 108 files, 160 MB |

"Changed" is the size of the whole files. The new bytes are much fewer, because conversations only grow
at the end.

What does not fit:

1. **It does not know git.** Half of the files are inside `.git`. Refs, the index and the objects arrive
   one by one and in any order, so a repository can be half new. Worktree entries go to a computer that
   does not have the worktree. This happened on 2026-12-25.
2. **It does not know a project.** A conflict is a copy of one file. Two halves of a change can come from
   two computers, and nobody is told.
3. **It does not know the logs of the agents.** A file that grows at the end is read and hashed again.
4. **It cannot take a live SQLite database.** `peti-sync` makes whole copies next to the originals: 2.0 GB.
5. **The ignore rules are not live.** `peti-sync` asks git in each repository and writes 80 lines of
   `.stignore`. A new build directory syncs until the next run.
6. **A failure is silent.** It stopped on 2026-12-25 at 19:09 after four starts in five seconds and an empty
   panic log. Nothing said so. The disk of the host was full: its journal stopped in the same minute with "No space
   left on device".

What it does well, and the replacement must do too: it writes a new file next to the old one and renames it,
it keeps replaced files for 30 days, it works again after days without a network, and it needs no server.

A useful fact: a walk through all of `~/dev` (212,000 files, no builds) took 1.2 s with a warm cache. So a
simple scan is enough to find changes. A watch can make it faster, but correctness must not need it.

## The idea

The unit is a **project**, not a file. A project moves from one consistent state to another, or not at all.

For each project and each pair of computers, tandem remembers the last state that both had (the base):

| Here | There | Result |
|---|---|---|
| same as the base | changed | take the state from there |
| changed | same as the base | give the state from here |
| changed | changed | **stop this project and say so**. No file is written |
| | equal to each other | the new base |

Other projects go on. A person or an agent solves a stopped project with git, or chooses one side. The other
side is kept.

## Kinds of data

- **Git project.** Commits travel with git's own protocol, and the refs of the other computer arrive under
  `refs/tandem/<computer>/`. A branch moves only forward. What is not committed (changed, new and staged files,
  and `.env`) travels as files, together with the commit that it belongs to. The index, locks, hooks and
  worktree entries stay on their computer. What git ignores stays too, except `.env*`. Git is asked at each scan,
  so there is no list to keep.
- **Other directory.** Files with their hashes, the same table.
- **Conversation of Claude or Codex.** If one file is the start of the other, only the tail travels. If not, both
  sides wrote: keep both, and say so.
- **Conversation of agy.** A copy through the backup function of SQLite, only while it is not open on the
  receiver. The longer one wins, as today.

## Which computer has what

The directory decides. Decided on 2026-12-26. One file, the same on each computer, has the groups and the
rules. The names here are examples:

```toml
[groups]
full = ["main"]            # everything, and agents run there
data = ["data-1", "data-2"] # everything, but nothing runs there; in other datacenters
mac = ["mmm"]
linux = ["x"]

[dirs]
"mac" = ["mac"]        # of the laptops, ~/dev/mac only goes to the Macs
"linux" = ["linux"]
"*" = ["mac", "linux"] # all the rest
```

- `full` and `data` have everything, always, and need no rule. The rules are for the other computers.
- The longest directory that fits wins. A computer that is not in the rule never gets the files, only the
  rule.
- A project that is moved to another directory follows the rule of the new one. A computer that is no longer in
  it removes its copy only when each computer in the new rule has confirmed the same state, and the copy stays
  among the replaced files for 30 days.
- A new computer is added to a group and gets the directories of that group.
- Laptops need not be awake at the same time: `main` or a data computer has it in between.
- What a computer has, it has completely. There is no lazy loading: a search through `~/dev` would find
  nothing in a missing project, or stop until all of it has loaded.
- Conversations go with their project: those of `~/dev/mac` go to the Macs, to `full` and to `data`.

## When `main` is lost

Decided on 2026-12-26: a few computers in different datacenters have everything, so that any of them can take
the place of `main`. Most of them are **data computers**: they only have the data and run no agents.

- A data computer has only tandem: no PyTTY, no agents, no tokens of `tokenhub`, no builds. It needs a disk and
  little else, so it is cheap, and there is little to break into. It never runs anything from a project, also
  no git hooks.
- It has no working copies that a person edits, so it never makes a change of its own and never a conflict. It
  passes on what the others have.
- After the loss of `main`, a new computer gets the peti recipe and copies all data from a data computer.
  Until then the laptops go on with the data computers.
- They are equal: no computer is the only one that takes changes. A laptop talks to each one that it reaches,
  so nothing has to be switched over when one is gone.
- A project shows on how many computers of `full` and `data` its newest state is. What only one computer has is not safe
  yet, and the status says so.
- A new one copies everything from the others and counts only when it has compared all of it.
- **A copy is not a backup.** A deletion or a broken file goes to all of them within seconds. So each one
  also keeps the earlier states by itself: 30 days, and no computer can delete those of another one.
- Each one has all code, conversations and what else is in `~/dev`, also secrets in it. So: encrypted disks, no
  open port except in the tailnet, and a login of its own.
- The sync has files, not running programs. The terminals and agents on `main` are gone with it; their
  conversations go on with `resume` on another computer. The setup of the computer comes from the peti recipe.

## Safety

- Before a write: no git lock, no running git command, and the files still have the state of the plan. Else it
  tries later.
- New files are written to a temporary directory on the same disk, checked by hash, and renamed.
- What a write replaces or deletes stays for 30 days, and `tandem undo <project>` brings it back.
- When the disk is almost full it stops and says so, before a write fails.
- If a plan deletes more than half of a project or empties it, it stops and asks.
- A project directory that disappeared is a question, never "all files deleted".
- `tandem status` and pytty show a peer that did not answer for an hour and each stopped project. A crash is
  a message too: silence is never good news.

## Parts

- A pure core in Rust: states in, plan out. It does no I/O, so tests can run each combination, and random
  histories of two and three computers.
- Scan and apply: small, with tests on real directories and real git.
- Transport: standard input and output of `tandem serve` on the other computer. `tyttyy` can carry it with the
  identity check and the device list that exist, or ssh. No port of its own.

## Order

1. Done: core, scan and `tandem compare`: only reads. It shows how `x` and `main` differ. This is needed in any case
   before Syncthing can go.
2. Built, on trial with tandem itself since 2026-12-26: two-way for projects that a person names. Syncthing leaves
   these out.
3. Conversations of Claude and Codex.
4. agy, then Syncthing off. `peti-sync move` uses tandem.

At each step the way back is to give the project to Syncthing again. The two never have the same project.

## Not solved yet

- Submodules, and repositories with several worktrees: the first version leaves them out and lists them.
- A conversation on a Mac: its directory name has the path of the home (`-Users-` instead of `-home-`).
- 102 of the git projects at the top of `~/dev` have no remote. tandem makes copies, but it is not a backup:
  `main` and `x` still need one.
