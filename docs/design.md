# tandem: the same projects and conversations on each computer

Status: a proposal. Nothing is built. `tandem` is a working name.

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
   panic log. Nothing said so. The cause is not known: its journal is on the host of the peti.
7. **All or a list.** A project is on a computer or on a list that a person edits.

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

## Lazy projects

Each computer knows the list of all projects: name, size, last change, which computers have it. A project is
**here** or **away**.

- `tandem get <project>` brings it. A hook of the shell and the start of an agent do the same for a project
  that is away. Its directory is there and empty except for a note.
- `tandem drop <project>` removes it here, only after another computer that always runs has confirmed the same
  state, hash by hash.
- `main` keeps everything. A new computer gets the list at once, and small projects by itself.
- Conversations are the same: the list at once, the last weeks by themselves, older ones when opened.

Files that load one by one through a mounted file system are rejected: git and the searches of agents read each
file, so a project would load completely anyway, slowly, and not without a network.

## Safety

- Before a write: no git lock, no running git command, and the files still have the state of the plan. Else it
  tries later.
- New files are written to a temporary directory on the same disk, checked by hash, and renamed.
- What a write replaces or deletes stays for 30 days, and `tandem undo <project>` brings it back.
- If a plan deletes more than half of a project or empties it, it stops and asks.
- A project directory that disappeared is **away**, never "all files deleted".
- `tandem status` and pytty show a peer that did not answer for an hour and each stopped project. A crash is
  a message too: silence is never good news.

## Parts

- A pure core in Rust: states in, plan out. It does no I/O, so tests can run each combination, and random
  histories of two and three computers.
- Scan and apply: small, with tests on real directories and real git.
- Transport: standard input and output of `tandem serve` on the other computer. `tyttyy` can carry it with the
  identity check and the device list that exist, or ssh. No port of its own.

## Order

1. Core, scan and `tandem compare`: only reads. It shows how `x` and `main` differ. This is needed in any case
   before Syncthing can go.
2. Two-way for one project that a person names. Syncthing leaves that project out.
3. Conversations of Claude and Codex.
4. `get`, `drop` and the list.
5. agy, then Syncthing off. `peti-sync move` uses tandem.

At each step the way back is to give the project to Syncthing again. The two never have the same project.

## Not solved yet

- Submodules, and repositories with several worktrees: the first version leaves them out and lists them.
- A conversation on a Mac: its directory name has the path of the home (`-Users-` instead of `-home-`).
- 102 of the git projects at the top of `~/dev` have no remote. tandem makes copies, but it is not a backup:
  `main` and `x` still need one.
