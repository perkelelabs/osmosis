# The same project on two computers

```sh
tandem sync perkelelabs/tandem -- koppi run main --              # ~/dev/perkelelabs/tandem here and there
tandem sync --use here perkelelabs/tandem -- koppi run main --   # after a stop: this side counts
tandem undo perkelelabs/tandem                                   # bring back what the last sync replaced here
```

`~/.config/tandem/projects` has the projects of the timer, one path below `~/dev` on each line. It must be the same on
both computers: `peti-sync` reads it too and tells Syncthing to leave these projects alone. `scripts/install-sync.sh`
installs the timer, on one computer of the two.

## What happens

tandem remembers the last state that both had, and compares it with the state of each side:

| Here | There | Result |
|---|---|---|
| as then | changed | taken from there |
| changed | as then | given |
| changed | changed | stops, writes nothing, and shows a notification |

It also stops when more than half of the files would go, or when a project is on one computer only.

The state is: the branch, all branches and tags, all files that git does not ignore, and `.env*`. The index, the
stash, hooks, settings and what git ignores stay on their computer. When a new commit arrives, what was
staged there is only changed, not staged.

## Safety

- It does nothing while git works there, or while a merge or a rebase is open.
- All new files are written to `.git/tandem-new` and checked by their hash first. A file that changed meanwhile
  stops the write.
- After the write it reads the project again. Only the same state on both becomes the new base.
- What was replaced stays for 30 days in `~/.local/state/tandem/undo`, and the old commits in `refs/tandem/undo`.
  An undo can be undone, and goes to the other computer like each other change.
- A write that breaks off in the middle stops the project at the next run. `tandem undo` brings the state before back.
- Programs that the project names (hooks, filters) do not run.

## Not synced yet

Projects with linked worktrees, submodules, a part of the history or of the files, a project inside, or a file above
200 MB. It says so and changes nothing. A project that only one computer has must be copied first.
